//! The Quectel driver against a mock modem, with an RTS line that goes dead.
//!
//! One test function: the driver's buffers are static, so a process has one instance.
#![cfg(feature = "test-mono")]

use std::{
    collections::VecDeque,
    future::poll_fn,
    sync::{Arc, Mutex},
    task::{Poll, Waker},
    time::Duration,
};

use embedded_io_async::{ErrorKind, ErrorType, Read, Write};
use sensor_link_firmware::{
    drivers::quectel::{Config, Credentials, ModemPower, Module, Quectel},
    mqtt::MqttClient,
    traits::{BaudRateControl, ErrorReport, Split, Suspend, Suspendable},
};

/// What an EG915N still sends after RTS went off. The real one sends about 1 kB,
/// here less, so that it stalls during `initialize()`.
const SENT_WITHOUT_RTS: usize = 24;

/// What the module sees on its RTS input
#[derive(Default, Clone, Copy, PartialEq)]
enum Rts {
    #[default]
    Works,
    /// Deasserted while the host has flow control on
    DeadWhenOn,
    /// Always deasserted: a broken line
    Broken,
}

#[derive(Default)]
struct Modem {
    powered: bool,
    /// Bytes on their way to the host
    output: VecDeque<u8>,
    line: Vec<u8>,
    commands: Vec<String>,
    reader: Option<Waker>,
    /// `AT+IFC=2,2` is active in the module
    module_flow_control: bool,
    host_flow_control: bool,
    rts: Rts,
    /// Bytes left before the module notices RTS
    credit: usize,
}

impl Modem {
    /// The module sees RTS deasserted, and acts on it
    fn limited(&self) -> bool {
        let deasserted = match self.rts {
            Rts::Works => false,
            Rts::DeadWhenOn => self.host_flow_control,
            Rts::Broken => true,
        };
        deasserted && self.module_flow_control
    }

    fn held(&self) -> bool {
        self.limited() && self.credit == 0
    }

    fn reply(&mut self, text: &str) {
        self.output.extend(text.as_bytes());
        self.wake();
    }

    fn wake(&mut self) {
        if let Some(waker) = self.reader.take() {
            waker.wake();
        }
    }

    fn receive(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            if byte != b'\r' {
                self.line.push(byte);
                continue;
            }
            let command = String::from_utf8(std::mem::take(&mut self.line)).unwrap();
            if self.powered {
                self.execute(&command);
            }
            self.commands.push(command);
        }
    }

    fn execute(&mut self, command: &str) {
        match command {
            "ATI" => {
                self.reply("\r\nQuectel\r\nEG915N\r\nRevision: EG915NEAAGR03A08M08\r\n\r\nOK\r\n")
            }
            "AT+CPIN?" => self.reply("\r\n+CPIN: READY\r\n\r\nOK\r\n"),
            "AT+CIMI" => self.reply("\r\n001010000000001\r\n\r\nOK\r\n"),
            "AT+QPOWD=1" => self.reply("\r\nOK\r\n\r\nPOWERED DOWN\r\n"),
            "AT+IFC=2,2" => {
                self.reply("\r\nOK\r\n");
                self.module_flow_control = true;
                self.credit = SENT_WITHOUT_RTS;
            }
            "AT+IFC=0,0" => {
                self.module_flow_control = false;
                self.reply("\r\nOK\r\n");
            }
            _ => self.reply("\r\nOK\r\n"),
        }
    }
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Modem>>);

impl Shared {
    fn with<T>(&self, f: impl FnOnce(&mut Modem) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    /// The commands since the last call
    fn take_commands(&self) -> Vec<String> {
        self.with(|modem| std::mem::take(&mut modem.commands))
    }
}

impl ErrorType for Shared {
    type Error = ErrorKind;
}

impl Write for Shared {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, ErrorKind> {
        self.with(|modem| modem.receive(buf));
        Ok(buf.len())
    }
}

impl Read for Shared {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
        poll_fn(|cx| {
            self.with(|modem| {
                let limited = modem.limited();
                let available = if limited {
                    modem.output.len().min(modem.credit)
                } else {
                    modem.output.len()
                };
                let len = available.min(buf.len());
                if len == 0 {
                    modem.reader = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                for (slot, byte) in buf.iter_mut().zip(modem.output.drain(..len)) {
                    *slot = byte;
                }
                if limited {
                    modem.credit -= len;
                }
                Poll::Ready(Ok(len))
            })
        })
        .await
    }
}

impl ErrorReport for Shared {
    fn error_occurred(&self) -> bool {
        false
    }
    fn reset_error(&mut self) {}
}

impl Suspendable for Shared {
    fn is_suspended(&self) -> bool {
        false
    }
    async fn await_resume(&self) {}
}

impl Suspend for Shared {
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
    fn is_suspended(&self) -> bool {
        false
    }
}

impl BaudRateControl for Shared {
    fn set_baud_rate(&mut self, _baud_rate: u32) {}
    fn get_baud_rate(&self) -> u32 {
        115_200
    }
    fn set_flow_control(&mut self, on: bool) -> bool {
        self.with(|modem| {
            modem.host_flow_control = on;
            modem.wake();
        });
        true
    }
}

impl Split<Shared, Shared> for Shared {
    fn split(self) -> (Shared, Shared, Shared) {
        (self.clone(), self.clone(), self)
    }
}

impl ModemPower for Shared {
    fn accepted(&self) -> &'static [Module] {
        Module::ANY
    }
    fn is_powered(&mut self) -> bool {
        self.with(|modem| modem.powered)
    }
    async fn power_on(&mut self) {
        self.with(|modem| {
            modem.powered = true;
            modem.module_flow_control = false;
            modem.output.clear();
            modem.line.clear();
        });
    }
    fn power_off(&mut self) {
        self.with(|modem| modem.powered = false);
    }
}

#[tokio::test(start_paused = true)]
async fn dead_rts_ends_without_flow_control() {
    let modem = Shared::default();
    let config = Config {
        host: "broker.invalid",
        port: 1883,
        use_tls: false,
    };
    let credentials = Credentials {
        ca_cert: "",
        client_cert: &[],
        client_key: &[],
    };
    let (mut driver, mut backend) = Quectel::new(modem.clone(), modem.clone(), config, credentials);
    let flow_control_on = |commands: &[String]| commands.iter().any(|c| c == "AT+IFC=2,2");

    let sessions = async {
        // Working RTS: a session leaves flow control on for the next one
        for _ in 0..2 {
            driver.initialize().await.unwrap();
            assert!(modem.with(|m| m.host_flow_control));
            MqttClient::disconnect(&mut driver).await.unwrap();
            assert!(flow_control_on(&modem.take_commands()));
        }

        for rts in [Rts::DeadWhenOn, Rts::Broken] {
            // RTS dies: the AT that checks flow control still passes, then the module stalls
            modem.with(|m| m.rts = rts);
            assert!(driver.initialize().await.is_err());
            assert!(modem.with(|m| m.held() && m.host_flow_control));
            assert!(flow_control_on(&modem.take_commands()));

            // It is found before the power-off, so the module still gets a clean one
            MqttClient::disconnect(&mut driver).await.unwrap();
            assert!(!modem.with(|m| m.host_flow_control));
            let commands = modem.take_commands();
            let powerdowns = commands.iter().filter(|c| *c == "AT+QPOWD=1").count();
            assert_eq!(powerdowns, 1, "{commands:?}");

            // From then on: no flow control, and the link works
            for _ in 0..2 {
                driver.initialize().await.unwrap();
                assert!(!modem.with(|m| m.host_flow_control));
                MqttClient::disconnect(&mut driver).await.unwrap();
                assert!(!flow_control_on(&modem.take_commands()));
            }

            // A day later it is tried again, and stays on if RTS works by then
            modem.with(|m| m.rts = Rts::Works);
            tokio::time::advance(Duration::from_secs(24 * 3600)).await;
            for _ in 0..2 {
                driver.initialize().await.unwrap();
                assert!(modem.with(|m| m.host_flow_control));
                MqttClient::disconnect(&mut driver).await.unwrap();
                assert!(flow_control_on(&modem.take_commands()));
            }
        }
    };
    tokio::select! {
        _ = sessions => {}
        _ = backend.read_incoming() => unreachable!(),
    }
}
