use super::TopicPayloadSerialize;
use crate::MAX_MESSAGE_LEN;
use serde::{Deserialize, Serialize};

/// Server time, sent on the `time` topic.
///
/// The server sends one in reply to every [TimeRequest], and one unrequested after
/// every device status for older firmware. Only a reply carries `request`.
#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "lowercase")]
pub struct Timestamp {
    /// Server time when sending, in microseconds since the unix epoch
    pub time: i64,

    /// Set when this answers a [TimeRequest]. Older firmware ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<TimeRequestEcho>,
}

impl Timestamp {
    pub fn unrequested(time: i64) -> Self {
        Self {
            time,
            request: None,
        }
    }
}

impl TopicPayloadSerialize<MAX_MESSAGE_LEN> for Timestamp {}

/// What a [Timestamp] reply carries about the [TimeRequest] it answers.
///
/// With the device's own send and receive times this gives the round trip
/// without the time the server held the request.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub struct TimeRequestEcho {
    /// [TimeRequest::origin], unchanged
    pub origin: i64,

    /// Server time when the request arrived, in microseconds since the unix epoch
    pub rx: i64,
}

/// Request for a [Timestamp] reply, sent on the `time_req` topic.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub struct TimeRequest {
    /// Opaque to the server, echoed back in [TimeRequestEcho::origin].
    /// Devices use their monotonic clock, so a wall-clock step cannot corrupt the round trip.
    pub origin: i64,
}

impl TopicPayloadSerialize<MAX_MESSAGE_LEN> for TimeRequest {}

#[cfg(test)]
mod test {
    use super::*;
    use crate::parse_json_payload;

    /// Wire shape of [Timestamp] before [TimeRequestEcho] existed
    #[derive(Deserialize)]
    struct LegacyTimestamp {
        time: i64,
    }

    #[test]
    fn legacy_firmware_ignores_echo() {
        let reply = Timestamp {
            time: 1_000_000,
            request: Some(TimeRequestEcho {
                origin: 42,
                rx: 999_000,
            }),
        };
        let bytes = reply.serialize_topic_payload().unwrap();

        let legacy: LegacyTimestamp = parse_json_payload(&bytes).unwrap();
        assert_eq!(legacy.time, 1_000_000);
    }

    #[test]
    fn unrequested_has_no_echo() {
        let bytes = Timestamp::unrequested(5).serialize_topic_payload().unwrap();
        assert_eq!(bytes.as_slice(), b"{\"time\":5}");

        let parsed: Timestamp = parse_json_payload(b"{\"time\":5}").unwrap();
        assert_eq!(parsed.request, None);
    }

    #[test]
    fn reply_round_trip() {
        let reply = Timestamp {
            time: 1_000_100,
            request: Some(TimeRequestEcho {
                origin: 77,
                rx: 1_000_000,
            }),
        };
        let bytes = reply.serialize_topic_payload().unwrap();
        let parsed: Timestamp = parse_json_payload(&bytes).unwrap();
        assert_eq!(parsed.time, reply.time);
        assert_eq!(parsed.request, reply.request);
    }

    #[test]
    fn request_round_trip() {
        let request = TimeRequest { origin: -3 };
        let bytes = request.serialize_topic_payload().unwrap();
        assert_eq!(parse_json_payload::<TimeRequest>(&bytes), Some(request));
    }
}
