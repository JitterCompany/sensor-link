//! AT Commands for Quectel modems (EC2x/EG915N)
//!
//! Commands are structured according to the quectel command manuals.
//! Each module defines commands, responses and URCs.

// Types are named after the AT commands they represent (CREG, QIURC, ...)
#![allow(clippy::upper_case_acronyms)]

pub mod file;
pub mod general;
pub mod http;
pub mod mqtt;
pub mod packetdomain;
pub mod ssl;
pub mod tcpip;

use core::fmt::Debug;

use atat::atat_derive::{AtatResp, AtatUrc};

#[derive(Debug, Clone, AtatResp)]
pub struct NoResponse;

#[derive(Clone, Debug)]
pub enum Urc {
    ModemReady,

    ModemOff,

    MQTTOpen(mqtt::urc::MQTTOpen),

    MQTTClose(mqtt::urc::MQTTClose),

    MQTTConnect(mqtt::urc::MQTTConnect),

    MQTTDisconnect(mqtt::urc::MQTTDisconnect),

    MQTTSubscribe(mqtt::urc::MQTTSubscribe),

    MQTTUnsubscribe(mqtt::urc::MQTTUnsubscribe),

    MQTTPublish(mqtt::urc::MQTTPublish),

    MQTTStatus(mqtt::urc::MQTTStatus),

    QIURC(tcpip::urc::QIURC),

    // This one is disabled, because atat cannot see the
    // difference between +CREG urc and the +CREG response
    CREG(general::urc::CREG),

    // This one is disabled, because atat cannot see the
    // difference between +CEREG urc and the +CEREG response
    EREG(general::urc::CREG),

    MQTTReceive(mqtt::urc::MQTTReceiveWithoutData),

    HTTPGet(http::responses::GetResponse),
    HTTPReadFile(http::responses::ReadFileResponse),
}

/// This enum only is used for detecting the prefix via atat::Parser.
/// Urc structs are parsed via a custom parser.
#[derive(Clone, AtatUrc, Debug)]
#[allow(dead_code)]
enum CustomUrc {
    #[at_urc("+DUMMY")]
    MQTTReceive(mqtt::urc::MQTTReceive),
}

#[derive(Clone, AtatUrc, Debug)]
enum DefaultUrc {
    #[at_urc("RDY")]
    ModemReady,

    #[at_urc("POWERED DOWN")]
    ModemOff,

    #[at_urc("+QMTOPEN")]
    MQTTOpen(mqtt::urc::MQTTOpen),

    #[at_urc("+QMTCLOSE")]
    MQTTClose(mqtt::urc::MQTTClose),

    #[at_urc("+QMTCONN")]
    MQTTConnect(mqtt::urc::MQTTConnect),

    #[at_urc("+QMTDISC")]
    MQTTDisconnect(mqtt::urc::MQTTDisconnect),

    #[at_urc("+QMTSUB")]
    MQTTSubscribe(mqtt::urc::MQTTSubscribe),

    #[at_urc("+QMTUNS")]
    MQTTUnsubscribe(mqtt::urc::MQTTUnsubscribe),

    #[at_urc("+QMTPUBEX")]
    MQTTPublish(mqtt::urc::MQTTPublish),

    #[at_urc("+QMTRECV")]
    MQTTReceive(mqtt::urc::MQTTReceiveWithoutData),

    #[at_urc("+QMTSTAT")]
    MQTTStatus(mqtt::urc::MQTTStatus),

    #[at_urc("+QIURC")]
    QIURC(tcpip::urc::QIURC),

    // This one is disabled, because atat cannot see the
    // difference between +CREG urc and the +CREG response
    // See https://github.com/BlackbirdHQ/atat/issues/179 for workaround.
    #[at_urc("+CREG_DISABLED")]
    CREG(general::urc::CREG),

    // This one is disabled, because atat cannot see the
    // difference between +CEREG urc and the +CEREG response
    #[at_urc("+CEREG_DISABLED")]
    EREG(general::urc::CREG),

    #[at_urc("+QHTTPGET")]
    HTTPGet(http::responses::GetResponse),

    #[at_urc("+QHTTPREADFILE")]
    HTTPReadFile(http::responses::ReadFileResponse),
}

impl atat::AtatUrc for Urc {
    type Response = Urc;

    fn parse(resp: &[u8]) -> Option<Self::Response> {
        <DefaultUrc as atat::AtatUrc>::parse(resp).map(|urc| match urc {
            DefaultUrc::ModemReady => Urc::ModemReady,
            DefaultUrc::ModemOff => Urc::ModemOff,
            DefaultUrc::MQTTOpen(urc) => Urc::MQTTOpen(urc),
            DefaultUrc::MQTTClose(urc) => Urc::MQTTClose(urc),
            DefaultUrc::MQTTConnect(urc) => Urc::MQTTConnect(urc),
            DefaultUrc::MQTTDisconnect(urc) => Urc::MQTTDisconnect(urc),
            DefaultUrc::MQTTSubscribe(urc) => Urc::MQTTSubscribe(urc),
            DefaultUrc::MQTTUnsubscribe(urc) => Urc::MQTTUnsubscribe(urc),
            DefaultUrc::MQTTPublish(urc) => Urc::MQTTPublish(urc),
            DefaultUrc::MQTTStatus(urc) => Urc::MQTTStatus(urc),
            DefaultUrc::QIURC(urc) => Urc::QIURC(urc),
            DefaultUrc::CREG(urc) => Urc::CREG(urc),
            DefaultUrc::EREG(urc) => Urc::EREG(urc),
            DefaultUrc::MQTTReceive(urc) => Urc::MQTTReceive(urc),
            DefaultUrc::HTTPGet(urc) => Urc::HTTPGet(urc),
            DefaultUrc::HTTPReadFile(urc) => Urc::HTTPReadFile(urc),
        })
    }
}

impl atat::Parser for Urc {
    fn parse(buf: &[u8]) -> Result<(&[u8], usize), atat::digest::ParseError> {
        let (line, len) = <DefaultUrc as atat::Parser>::parse(buf)
            .or_else(|_| <CustomUrc as atat::Parser>::parse(buf))?;

        // Only the short "+QMTRECV: <client_idx>,<recv_id>" notification is a
        // URC. Payload-carrying "+QMTRECV:" lines are responses to an
        // AT+QMTRECV read command and must be left for the response parser.
        // The digester cannot tell them apart by position: depending on UART
        // chunking, a response may sit at the start of the ingress buffer
        // just like a URC does.
        if line.starts_with(b"+QMTRECV") && !is_qmtrecv_notification(line) {
            return Err(atat::digest::ParseError::NoMatch);
        }
        Ok((line, len))
    }
}

/// Matches "+QMTRECV: <int>,<int>" with nothing after it.
fn is_qmtrecv_notification(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"+QMTRECV:") else {
        return false;
    };
    let mut commas = 0;
    rest.iter().all(|&c| match c {
        b'0'..=b'9' | b' ' => true,
        b',' => {
            commas += 1;
            true
        }
        _ => false,
    }) && commas == 1
}

pub trait URCParse<T: Debug + Default> {
    type Res: core::convert::TryInto<T>;
    fn val(&self) -> Self::Res;

    fn parse(&self) -> T {
        self.val().try_into().unwrap_or_default()
    }
}

#[derive(PartialEq, Clone, Copy)]
pub enum UrcVariant {
    ModemReady,
    ModemOff,
    MQTTOpen,
    MQTTClose,
    MQTTConnect,
    MQTTDisconnect,
    MQTTSubscribe,
    MQTTUnsubscribe,
    MQTTReceive,
    MQTTPublish,
    MQTTStatus,
    QIURC,
    CREG,
    EREG,
    HTTPGet,
    HTTPReadFile,
}

impl UrcVariant {
    /// Timeout in ms: how long to wait for this URC to occur
    pub const fn timeout(&self) -> u32 {
        // The module gives up by itself first, so that its result is not lost
        const PACKET_MS: u32 = mqtt::PACKET_TIMEOUT_S as u32 * 1000;
        const ACKED_MS: u32 = PACKET_MS * mqtt::PACKET_TRIES as u32 + mqtt::RESULT_MARGIN_MS;

        match self {
            // Quectel's maximum, 120 s
            UrcVariant::MQTTOpen => 120_000 + mqtt::RESULT_MARGIN_MS,
            UrcVariant::MQTTClose => 31_000,
            UrcVariant::MQTTConnect => PACKET_MS + mqtt::RESULT_MARGIN_MS,
            UrcVariant::MQTTDisconnect => 31_000,
            UrcVariant::MQTTSubscribe => ACKED_MS,
            UrcVariant::MQTTUnsubscribe => ACKED_MS,
            UrcVariant::MQTTReceive => 0,
            UrcVariant::MQTTPublish => ACKED_MS,

            // Received if modem is booted. Normally within 15 seconds after power-on, max timeout not specified by Quectel..
            UrcVariant::ModemReady => 20_000,

            // Received when modem shuts down (AT+QPOWD)
            UrcVariant::ModemOff => 65_000,

            // Is send when status changes, so timeout not relevant.
            UrcVariant::MQTTStatus => 0,

            UrcVariant::QIURC => 0,
            // Wait for 90 / 60 seconds according to TCP flow chart.
            UrcVariant::CREG => 90_000,
            UrcVariant::EREG => 60_000,
            UrcVariant::HTTPGet => 60_000,      // todo
            UrcVariant::HTTPReadFile => 60_000, // todo
        }
    }
}

impl Urc {
    pub fn variant(&self) -> UrcVariant {
        match self {
            Urc::ModemReady => UrcVariant::ModemReady,
            Urc::ModemOff => UrcVariant::ModemOff,
            Urc::MQTTClose(_) => UrcVariant::MQTTClose,
            Urc::MQTTConnect(_) => UrcVariant::MQTTConnect,
            Urc::MQTTOpen(_) => UrcVariant::MQTTOpen,
            Urc::MQTTDisconnect(_) => UrcVariant::MQTTDisconnect,
            Urc::MQTTSubscribe(_) => UrcVariant::MQTTSubscribe,
            Urc::MQTTUnsubscribe(_) => UrcVariant::MQTTUnsubscribe,
            Urc::MQTTReceive(_) => UrcVariant::MQTTReceive,
            Urc::MQTTPublish(_) => UrcVariant::MQTTPublish,
            Urc::MQTTStatus(_) => UrcVariant::MQTTStatus,
            Urc::QIURC(_) => UrcVariant::QIURC,
            Urc::CREG(_) => UrcVariant::CREG,
            Urc::EREG(_) => UrcVariant::EREG,
            Urc::HTTPGet(_) => UrcVariant::HTTPGet,
            Urc::HTTPReadFile(_) => UrcVariant::HTTPReadFile,
        }
    }
}
#[allow(unused)]
#[cfg(test)]
mod test {

    use super::*;
    use crate::{drivers::quectel::ContextId, utils::LossyStr};
    use atat::{AtatCmd, DefaultDigester, DigestResult, Digester};

    #[test]
    fn test_urc_parsing() {
        let mut digester = DefaultDigester::<Urc>::new();

        let input = String::try_from("\r\n+QMTRECV: 1,0\r\n").unwrap();
        let res = digester.digest(input.as_bytes());
        match res {
            (DigestResult::Urc(urc_line), _) => {
                if let Some(urc) = <Urc as atat::AtatUrc>::parse(urc_line) {
                    println!("urc: {urc:?}");
                } else {
                    println!("Parsing URC FAILED: {:?}", LossyStr(urc_line));
                    panic!("parsing failed");
                }
            }
            _ => {
                panic!("unexpected result");
            }
        }
    }

    #[test]
    fn test_urc_with_read_command() {
        simple_logger::init().ok();
        let mut digester = DefaultDigester::<Urc>::new();

        let input = String::from(
            "\r\n+QMTRECV: 1,0\r\n+QMTRECV: 1,0,\"t/dev/commands\",16,\"{\"cmd\": \"blink\"}\"\r\n\r\nOK\r\n",
        );
        let res = digester.digest(input.as_bytes());
        let swallowed = match res {
            (DigestResult::Urc(urc_line), swallowed) => {
                if let Some(urc) = <Urc as atat::AtatUrc>::parse(urc_line) {
                    println!("urc: {urc:?}");
                } else {
                    println!("Parsing URC FAILED: {:?}", LossyStr(urc_line));
                    panic!("parsing failed");
                }
                swallowed
            }
            _ => {
                panic!("unexpected result");
            }
        };
        println!("Swallowed: {}", swallowed);
        println!("rest: {:?}", input.split_at(swallowed).1);

        let rest = String::from(
            "+QMTRECV: 1,0,\"t/dev/commands\",16,\"{\"cmd\": \"blink\"}\"\r\n\r\nOK\r\n",
        );

        let res = digester.digest(rest.as_bytes());

        match res {
            (DigestResult::Response(bytes), swallowed) => {
                println!("rest recognized as Response");
            }
            res => {
                panic!("unexpected result: {res:?}");
            }
        };
    }

    #[test]
    fn test_cmd_qmtpubex() {
        use atat::AtatLen;

        let publish_cmd = mqtt::PublishPrepare {
            client_idx: ContextId(1),
            msg_id: 65535,
            qos: 2,
            retain: 0,
            topic: heapless::String::try_from("my_topic_is_40_characters_long1234567890").unwrap(),
            msg_len: 65535,
        };
        let mut buff = [0; 128];
        let len = publish_cmd.write(&mut buff);
        let serialized = core::str::from_utf8(&buff[..len]).unwrap();
        assert_eq!(
            serialized,
            "AT+QMTPUBEX=1,65535,2,0,\"my_topic_is_40_characters_long1234567890\",65535\r"
        );
        assert_eq!(serialized.len(), 73);
        assert_eq!(mqtt::PublishPrepare::LEN, 66);
        assert!(mqtt::PublishPrepare::MAX_LEN > serialized.len());
    }

    #[test]
    fn test_cmd_qeng_servingcell() {
        let cmd = general::GetServingCell;
        let mut buff = [0; 32];
        let len = cmd.write(&mut buff);
        assert_eq!(
            core::str::from_utf8(&buff[..len]).unwrap(),
            "AT+QENG=\"servingcell\"\r"
        );

        let mut digester = DefaultDigester::<Urc>::new();
        // Captured from an EC21
        let input = "\r\n+QENG: \"servingcell\",\"NOCONN\",\"LTE\",\"FDD\",204,08,A0B20,183,1300,3,5,5,7B0D,-92,-13,-58,6,-\r\n\r\nOK\r\n";
        let (DigestResult::Response(res), _) = digester.digest(input.as_bytes()) else {
            panic!("not a response");
        };
        let cell = cmd.parse(res).unwrap().cell.unwrap();
        assert_eq!(cell.ci, 0xA0B20);
        assert_eq!(cell.tac, 0x7B0D);
        assert_eq!(cell.rsrp, Some(-92));
    }
}

#[cfg(test)]
mod qmtrecv_classification {
    use super::*;
    use atat::{DefaultDigester, DigestResult, Digester};

    /// A payload-carrying +QMTRECV line at the start of the ingress buffer
    /// (as the EG915N delivers it) must classify as a response, not a URC,
    /// and deserialize including the quote-wrapped payload.
    #[test]
    fn test_qmtrecv_read_response_at_buffer_start() {
        let mut digester = DefaultDigester::<Urc>::new();
        // Exact line captured from an EG915N in response to AT+QMTRECV=1,1
        let input = "\r\n+QMTRECV: 1,1,\"server/status\",4,\"\"ok\"\"\r\n\r\nOK\r\n";
        let res = digester.digest(input.as_bytes());
        match res {
            (DigestResult::Response(Ok(bytes)), _) => {
                let resp = atat::serde_at::from_slice::<mqtt::urc::MQTTReceive>(bytes)
                    .expect("deserialize");
                assert_eq!(resp.msg_id, 1);
                assert_eq!(resp.topic.as_str(), "server/status");
                assert_eq!(resp.payload.bytes.as_slice(), b"\"ok\"");
            }
            res => panic!("not a response: {res:?}"),
        }
    }

    /// The short notification form must still be detected as a URC.
    #[test]
    fn test_qmtrecv_notification_still_urc() {
        let mut digester = DefaultDigester::<Urc>::new();
        let input = "\r\n+QMTRECV: 1,3\r\n";
        match digester.digest(input.as_bytes()) {
            (DigestResult::Urc(line), _) => {
                let urc = <Urc as atat::AtatUrc>::parse(line).expect("parse URC");
                let Urc::MQTTReceive(notify) = urc else {
                    panic!("wrong URC variant");
                };
                assert_eq!(notify.recv_id, 3);
            }
            res => panic!("not a URC: {res:?}"),
        }
    }
}
