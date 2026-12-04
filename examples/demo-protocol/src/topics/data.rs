pub struct Data<const MAX_N_SAMPLES: usize = 100> {
    /// Timestamps (microseconds)
    pub t: heapless::Vec<i64, MAX_N_SAMPLES>,

    /// Sampling frequency (Hz)
    pub fs: f32,

    pub board_temperature: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub vbus: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub ibus: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub vsys: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub pm1: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub pm2_5: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub pm4: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub pm10: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub humidity: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub ambient_temperature: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub voc_index: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub nox_index: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub co2: heapless::Vec<f32, MAX_N_SAMPLES>,
    pub hcho: heapless::Vec<f32, MAX_N_SAMPLES>,
}

#[cfg(feature = "use-std")]
pub mod std {
    pub struct Data {
        /// Timestamps (microseconds)
        pub t: Vec<i64>,
        /// Sampling frequency (Hz)
        pub fs: f32,
        pub board_temperature: Vec<f32>,
        pub vbus: Vec<f32>,
        pub ibus: Vec<f32>,
        pub vsys: Vec<f32>,
        pub pm1: Vec<f32>,
        pub pm2_5: Vec<f32>,
        pub pm4: Vec<f32>,
        pub pm10: Vec<f32>,
        pub humidity: Vec<f32>,
        pub ambient_temperature: Vec<f32>,
        pub voc_index: Vec<f32>,
        pub nox_index: Vec<f32>,
        pub co2: Vec<f32>,
        pub hcho: Vec<f32>,
    }

    impl From<super::Data> for Data {
        fn from(data: super::Data) -> Self {
            let super::Data {
                t,
                fs,
                board_temperature,
                vbus,
                ibus,
                vsys,
                pm1,
                pm2_5,
                pm4,
                pm10,
                humidity,
                ambient_temperature,
                voc_index,
                nox_index,
                co2,
                hcho,
            } = data;
            Self {
                t: t.to_vec(),
                fs,
                board_temperature: board_temperature.to_vec(),
                vbus: vbus.to_vec(),
                ibus: ibus.to_vec(),
                vsys: vsys.to_vec(),
                pm1: pm1.to_vec(),
                pm2_5: pm2_5.to_vec(),
                pm4: pm4.to_vec(),
                pm10: pm10.to_vec(),
                humidity: humidity.to_vec(),
                ambient_temperature: ambient_temperature.to_vec(),
                voc_index: voc_index.to_vec(),
                nox_index: nox_index.to_vec(),
                co2: co2.to_vec(),
                hcho: hcho.to_vec(),
            }
        }
    }
}
