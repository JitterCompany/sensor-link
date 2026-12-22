//! What is set at build time, through `MODEM_*` environment variables.

use embassy_time::Duration;

/// Host name or address of the test server. Without it only the link is tested.
pub const SERVER: Option<&str> = option_env!("MODEM_SERVER");
/// Access point. Without it the module keeps the one stored in it.
pub const APN: Option<&str> = option_env!("MODEM_APN");
/// The modem goes to the fastest rate up to this one that works.
pub const MAX_BAUDRATE: u32 = number(option_env!("MODEM_MAX_BAUD"), 1_000_000) as u32;
/// Only the runs whose name starts with one of these, separated by commas
pub const ONLY: &str = match option_env!("MODEM_ONLY") {
    Some(prefixes) => prefixes,
    None => "",
};
/// How long each run sends
pub const RUN_TIME: Duration = Duration::from_secs(number(option_env!("MODEM_RUN_SECS"), 30));
/// How often the whole list of runs is done
pub const ROUNDS: u64 = number(option_env!("MODEM_ROUNDS"), 3);

/// The default ports of the test server: plain, TLS
pub const RAW_PORTS: (u16, u16) = (5001, 5002);
pub const HTTP_PORTS: (u16, u16) = (8080, 8443);
pub const MQTT_PORTS: (u16, u16) = (1883, 8883);

const fn number(text: Option<&str>, default: u64) -> u64 {
    match text {
        None => default,
        Some(text) => match u64::from_str_radix(text, 10) {
            Ok(number) => number,
            Err(_) => panic!("a MODEM_* number is not a number"),
        },
    }
}
