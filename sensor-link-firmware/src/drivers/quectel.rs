//! Quectel modem driver (EC21/EC25/EG915N)

mod apn;
mod commands;
mod config;
mod module;
mod power;
mod types;

use core::{
    fmt::Write as _,
    marker::PhantomData,
    sync::atomic::{AtomicBool, Ordering},
};

use atat::{
    asynch::AtatClient, AtatIngress, DefaultDigester, Ingress, UrcChannel, UrcSubscription,
};
use embedded_io_async::{Read, Write};
use heapless::{spsc, String, Vec};
use sensor_link_protocol::{
    event::CellInfo,
    info::{Iccid, VersionString, VERSION_STRING_MAX_LEN},
    Error, MAX_FILE_CHUNK_LEN, MAX_MESSAGE_LEN, MAX_TOPIC_LEN,
};
use static_cell::StaticCell;

use crate::{
    drivers::{quectel::commands::mqtt::urc::MQTTReceive, ATClient},
    monotonic_time::{delay_ms, now, FutureTimeout},
    mqtt::{Event, FileError, MqttClient, Will},
    traits::{BaudRateControl, ErrorReport, Split, Suspend, Suspendable},
};

use commands::{file::responses::Upload, general::FlowControl, *};
use types::*;

pub use config::Config;
pub use module::Module;
#[allow(deprecated)]
pub use power::{DiscreteEg915, Eg915, MiniPcie, ModemPower, ModemVariant, SlModemSlot};

use self::mqtt::urc::MqttAck;

const INGRESS_BUF_SIZE: usize = 2048;
const URC_CAPACITY: usize = 128;
const URC_SUBSCRIBERS: usize = 1;
const URC_QUEUE_LEN: usize = 6; // EC2x and EG915N have 5 slots (0-4) for receiving mqtt messages.
const MQTT_CONTEXT: ContextId = ContextId(1);
const TLS_CONTEXT: ContextId = ContextId(2);
const HTTP_CONTEXT: ContextId = ContextId(3);

const TEST_FILE: &str = "Test File 123!\n";
const TMP_FILE: &str = "UFS:tmp.file";
const TMP_FILE_STORAGE: &str = "UFS";

/// Maximum number of bytes fetched per HTTP range request.
/// A download is fetched in slices that are read out (and deleted) one by one.
const DOWNLOAD_SLICE_LEN: u32 = 16000;

/// Attempts to fetch or read out one slice before the download fails.
const SLICE_ATTEMPTS: u32 = 3;

/// Wait for the `+QHTTPGET` of a cancelled request. It normally follows `AT+QHTTPSTOP` at once;
/// if no request was in progress, nothing comes.
const HTTP_STOP_URC_WAIT_MS: u32 = 3000;

/// Wait before retrying a slice, after the request has been cancelled.
const SLICE_RETRY_DELAY_MS: u32 = 2000;

/// Seconds the modem waits for the request header after `CONNECT`.
const GET_HEADER_INPUT_TIME_S: u16 = 5;

/// Seconds the modem waits for the server: for the `+QHTTPGET` response (`<rsptime>`), which also
/// bounds `CONNECT`, and between two packets of the response body (`<wait_time>`).
const HTTP_RSP_TIME_S: u16 = 30;

/// Seconds the modem may spend on the TLS handshake. Shorter than [HTTP_RSP_TIME_S], so a stuck
/// handshake ends within the GET instead of outlasting our waits.
const HTTP_NEGOTIATE_TIME_S: u16 = 20;

/// Seconds the modem may spend on the TLS handshake with the broker (default 300). Shorter
/// than the wait for `+QMTOPEN`, so the modem reports a stuck handshake before we give up.
const MQTT_NEGOTIATE_TIME_S: u16 = 60;

const _: () = assert!(MQTT_NEGOTIATE_TIME_S as u32 * 1000 < UrcVariant::MQTTOpen.timeout());
const _: () = assert!(HTTP_NEGOTIATE_TIME_S < HTTP_RSP_TIME_S);
const _: () =
    assert!(<http::GETWithHeader as atat::AtatCmd>::MAX_TIMEOUT_MS > HTTP_RSP_TIME_S as u32 * 1000);

/// Maximum length of a download URL, matching the length of the announced firmware update URL.
const MAX_URL_LEN: usize = 128;

/// Maximum length of the request header sent with a ranged GET.
const MAX_REQUEST_HEADER_LEN: usize = 512;
const CA_FILE: &str = "UFS:cacert.pem";
const CLIENT_CERT_FILE: &str = "UFS:client.crt";
const CLIENT_KEY_FILE: &str = "UFS:client.key";

static RES_SLOT: atat::ResponseSlot<INGRESS_BUF_SIZE> = atat::ResponseSlot::new();
static URC_CHANNEL: atat::UrcChannel<Urc, URC_CAPACITY, URC_SUBSCRIBERS> = UrcChannel::new();

/// Must be >= the largest AT command (AtatCmd::MAX_LEN).
/// Note: this is not necessarily the same as sensor_link_protocol::MAX_MESSAGE_LEN since
/// publish data does not use the command buffer..
const CMD_BUF_SIZE: usize = 1548;
static ERROR_OCCURRED: AtomicBool = AtomicBool::new(false);
static INGRESS_BUF: StaticCell<[u8; INGRESS_BUF_SIZE]> = StaticCell::new();
static CMD_BUF: StaticCell<[u8; CMD_BUF_SIZE]> = StaticCell::new();

pub const DEFAULT_BAUDRATE: u32 = 115200;

/// `AT+QPOWD` is refused for a while after boot (an EC21 accepts it about 9 s
/// after `RDY`), so it is sent again at this interval until accepted.
const POWERDOWN_RETRY_MS: u32 = 1_000;
/// Quectel's limit: cut the supply if `POWERED DOWN` has not come by then,
/// counted from the first `AT+QPOWD`.
const POWERDOWN_LIMIT_MS: u32 = 65_000;
/// This many `AT+QPOWD` in a row without any reply: the module has stopped talking.
const POWERDOWN_SILENT_ATTEMPTS: u32 = 5;
/// Wait after `POWERED DOWN` before cutting the supply. Quectel asks 3 s for the
/// EG91xN; an EC21 stays busy for about 2.5 s after the URC.
const POWERED_DOWN_SETTLE_MS: u32 = 3_000;
/// After the module answered during boot: how long its RDY may still be in flight.
const RDY_DRAIN_MS: u32 = 500;
/// A module sends a response without pauses. After this long without a byte, the rest of
/// a partial one is lost. The commands with a sized response wait longer than this, so
/// it is gone before the next command.
const PARTIAL_RESPONSE_MS: u32 = 500;
const _: () = assert!(<file::Read as atat::AtatCmd>::MAX_TIMEOUT_MS > PARTIAL_RESPONSE_MS);
const _: () = assert!(<mqtt::Receive as atat::AtatCmd>::MAX_TIMEOUT_MS > PARTIAL_RESPONSE_MS);
/// AT attempts at a new baud rate before it counts as failed.
const SWITCH_AT_ATTEMPTS: usize = 4;
/// `AT` attempts without an answer before RTS/CTS is suspected.
const FLOW_CONTROL_AT_ATTEMPTS: usize = 3;

pub struct Credentials {
    pub ca_cert: &'static str,
    pub client_cert: &'static [u8],
    pub client_key: &'static [u8],
}

/// Driver for Quectel EC21/EC25/EG915N modems.
pub struct Quectel<W: Write, R: Read + ErrorReport + Suspendable, V: ModemPower, U: Suspend> {
    _phantom: PhantomData<R>,
    client: ATClient<'static, W, INGRESS_BUF_SIZE>,
    urc_subscription: UrcSubscription<'static, Urc, URC_CAPACITY, URC_SUBSCRIBERS>,
    unexpected_urc_queue: spsc::Queue<Urc, URC_QUEUE_LEN>,

    power: V,
    uart: U,
    config: Config,
    /// During first boot we need to do some
    /// extra initialization.
    first_boot: bool,

    apn: apn::APN,

    /// The rate the module last answered at.
    baudrate_determined: Option<u32>,
    /// The module found by `ATI`, once identified.
    module: Option<Module>,
    /// Rates that could not be proven since the MCU started
    failed_baudrates: Vec<u32, 3>,
    flow_control: FlowControlState,

    credentials: Credentials,

    // State
    /// Indicates that we might have missed messages.
    packets_missed: bool,

    /// Keeps track of last received message id
    /// Can be used to detect missed messages
    last_rx_msg_id: u16,

    /// Keeps track of last sent message id
    /// can be used to match acks (QOS>1)
    next_tx_msg_id: u16,

    file_handle: Option<u32>,

    /// Progress of the download in progress, if any.
    download: Option<Download>,

    /// URC that needs to be handled
    urc: Option<Urc>,
}

/// RTS/CTS on this link
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlowControlState {
    /// Off for now. Turned on after the baud rate switch, if the host has the pins.
    Off,
    On,
    /// The module only answered without it: stays off until the MCU restarts
    Failed,
}

/// Progress of a file download that is fetched in slices via HTTP range requests.
struct Download {
    url: String<MAX_URL_LEN>,

    /// Offset in the downloaded file of the slice stored in [TMP_FILE].
    slice_offset: u32,

    /// Length of the slice stored in [TMP_FILE], 0 when none is stored.
    slice_len: u32,

    /// Bytes of the stored slice that have been read out.
    slice_read: u32,

    /// The whole file has been requested: the last slice was shorter than requested.
    complete: bool,
}

impl Download {
    fn slice_remaining(&self) -> u32 {
        self.slice_len - self.slice_read
    }
}

/// Split an `http(s)://host[:port]/path` URL into its host (including port) and path parts.
fn split_url(url: &str) -> Option<(&str, &str)> {
    let host_and_path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;

    Some(match host_and_path.find('/') {
        Some(path_start) => host_and_path.split_at(path_start),
        None => (host_and_path, "/"),
    })
}

pub struct QuectelBackend<R: Read + ErrorReport + Suspendable> {
    ingress: Ingress<
        'static,
        DefaultDigester<Urc>,
        Urc,
        INGRESS_BUF_SIZE,
        URC_CAPACITY,
        URC_SUBSCRIBERS,
    >,
    rx: R,
}

impl<W, R, V, U> Quectel<W, R, V, U>
where
    W: Write,
    V: ModemPower,
    R: Read + ErrorReport + Suspendable,
    U: Suspend + BaudRateControl,
{
    /// Note: only a single instance per firmware image is supported,
    /// as the atat buffers and channels are statically allocated.
    pub fn new(
        uart: impl Split<W, R, U>,
        power: V,
        config: Config,
        credentials: Credentials,
    ) -> (Self, QuectelBackend<R>) {
        let ingress = Ingress::new(
            digester(),
            INGRESS_BUF.init([0; INGRESS_BUF_SIZE]),
            &RES_SLOT,
            &URC_CHANNEL,
        );

        let (uart, tx, rx) = uart.split();

        let client: ATClient<'_, W, INGRESS_BUF_SIZE> =
            ATClient::new(tx, &RES_SLOT, CMD_BUF.init([0; CMD_BUF_SIZE]));
        let urc_subscription = URC_CHANNEL.subscribe().unwrap();

        (
            Self {
                _phantom: PhantomData,
                client,
                urc_subscription,
                unexpected_urc_queue: spsc::Queue::new(),

                power,
                config,
                uart,
                first_boot: true,
                apn: apn::FALLBACK,
                baudrate_determined: None,
                module: None,
                failed_baudrates: Vec::new(),
                flow_control: FlowControlState::Off,
                credentials,

                packets_missed: false,
                last_rx_msg_id: 0,
                next_tx_msg_id: 0,
                file_handle: None,
                download: None,
                urc: None,
            },
            QuectelBackend { ingress, rx },
        )
    }

    pub async fn initialize(&mut self) -> Result<(), Error<atat::Error>> {
        // Turn on modem only if it is not already on
        let booting = self.turn_on().await;
        self.module = None;

        let boot_timeout_ms = if booting {
            UrcVariant::ModemReady.timeout()
        } else {
            0
        };
        // The module forgets AT+IFC on a power cycle, and may have rebooted on its own
        let host_flow_control = self.uart.set_flow_control(false);
        if self.flow_control == FlowControlState::On {
            self.flow_control = FlowControlState::Off;
        }
        self.find_baudrate(boot_timeout_ms).await?;
        if booting {
            // RDY came at the rate the module answers at, or was lost at another rate.
            let _ = self
                .inner_await_urc(UrcVariant::ModemReady)
                .with_timeout_ms(RDY_DRAIN_MS)
                .await;
        }
        let module = self.identify().await?;
        if host_flow_control {
            // A module that stayed powered can still have it on, and the AT&W of
            // a baud rate switch would store it.
            if let Err(err) = self.client.send(&set_flow_control(FlowControl::None)).await {
                log::warn!(target: "quectel", "AT+IFC=0,0 failed: {err:?}");
            }
        }
        self.switch_baudrate(module).await?;
        if host_flow_control && self.flow_control != FlowControlState::Failed {
            self.enable_flow_control().await;
        }

        let cmd = general::ATE { value: 0 };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // let cmd = general::GetManufacturerId;
        // let manuf_id = self.client.send(&cmd).await.map_err(Error::Client)?;
        // log::debug!(target: "quectel","ID: {manuf_id:?}");

        // let cmd = general::GetSoftwareVersion;
        // let version = self.client.send(&cmd).await.map_err(Error::Client)?;
        // log::debug!(target: "quectel","Software version: {version:?}");

        let cpin_cmd = general::CPIN;
        let mut retries = 20; // Manual says to reboot after 20 secs
        while let Err(err) = self.client.send(&cpin_cmd).await {
            delay_ms(1000).await;
            retries -= 1;
            if retries == 0 {
                return Err(Error::Client(err));
            }

            let cmd = general::ATE { value: 0 };
            self.client.send(&cmd).await.map_err(Error::Client)?;
        }

        self.try_autodetect_apn().await;

        if self.first_boot {
            match self.ensure_provisioned_all().await {
                // Provisioning succesfull: toggle flag to skip it next time
                Ok(_) => self.first_boot = false,

                // Timeout: try to detect if the modem is still in usable state. If so,
                // ignore and assume the provisioning was probably succesfull sometime
                // earlier. Other errors are ignored on the same assumption.
                Err(orig_error) => {
                    if let Error::Client(atat::Error::Timeout) = orig_error {
                        let model = self.modem_model().await;
                        let module = Module::from_model(&model);

                        if model.is_empty() || !self.power.accepted().contains(&module) {
                            log::warn!(target: "quectel", "provisioning failed (modem model detected as '{model}')");
                            return Err(orig_error);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Ensure all required files are provisioned into the modem
    async fn ensure_provisioned_all(&mut self) -> Result<(), Error<atat::Error>> {
        self.ensure_provisioned(CA_FILE, self.credentials.ca_cert.as_bytes())
            .await?;
        self.ensure_provisioned(CLIENT_CERT_FILE, self.credentials.client_cert)
            .await?;
        self.ensure_provisioned(CLIENT_KEY_FILE, self.credentials.client_key)
            .await
    }

    /// The module found by `ATI` at the last power-on
    pub fn module(&self) -> Option<Module> {
        self.module
    }

    /// Find the rate the module answers at: the last one that worked, then the fixed set.
    /// Retries for `boot_timeout_ms`, so a booting module is found at any rate.
    /// Does not rely on its RDY at a guessed rate.
    async fn find_baudrate(&mut self, boot_timeout_ms: u32) -> Result<u32, Error<atat::Error>> {
        let started = now();
        let rates = module::probe_rates(self.baudrate_determined);
        loop {
            for &rate in &rates {
                self.uart.set_baud_rate(rate);
                delay_ms(1).await;

                let cmd = general::AT;
                // The first command after a rate change can be lost or garbled. So
                // a rate gets two tries, and an answer is confirmed with one more.
                let answered =
                    self.client.send(&cmd).await.is_ok() || self.client.send(&cmd).await.is_ok();
                if answered && self.client.send(&cmd).await.is_ok() {
                    log::debug!(target: "quectel", "Modem answers at {rate} baud");
                    self.baudrate_determined = Some(rate);
                    return Ok(rate);
                }
            }
            if now().micros_since(&started) / 1000 >= u64::from(boot_timeout_ms) {
                break;
            }
        }
        log::error!(target: "quectel", "AT failed at every baud rate");
        self.baudrate_determined = None;
        Err(Error::TimeOut)
    }

    /// Identify the module with `ATI`, and check that this host accepts it.
    async fn identify(&mut self) -> Result<Module, Error<atat::Error>> {
        let info = self
            .client
            .send(&general::IdentificationInformation)
            .await
            .map_err(Error::Client)?;
        let module = Module::from_model(&info.model);
        self.module = Some(module);

        if !self.power.accepted().contains(&module) {
            log::error!(target: "quectel", "Module '{}' is not supported on this host", info.model);
            return Err(Error::UnsupportedModem);
        }
        if module == Module::Other {
            log::warn!(target: "quectel", "Unknown module '{}': running fallback parameters", info.model);
        } else {
            log::info!(target: "quectel", "Module: {} ({module:?})", info.model);
        }
        Ok(module)
    }

    /// Move to the fastest rate the module supports and that has not failed,
    /// prove it with a few commands, and only then store it with `AT&W`. A rate
    /// that fails is skipped until the MCU restarts. The module then still has
    /// its old rate stored, so the next power cycle finds it there.
    async fn switch_baudrate(&mut self, module: Module) -> Result<(), Error<atat::Error>> {
        let target = module.best_baudrate(self.power.max_baudrate(), &self.failed_baudrates);
        let current = self.baudrate_determined.unwrap_or(DEFAULT_BAUDRATE);
        if current >= target {
            return Ok(());
        }

        let cmd = general::SetBaudRate { rate: target };
        if let Err(err) = self.client.send(&cmd).await {
            log::warn!(target: "quectel", "AT+IPR={target} refused: {err:?}");
            let _ = self.failed_baudrates.push(target);
            return Ok(());
        }
        log::debug!(target: "quectel","Try setting Baudrate to {target}");
        self.uart.set_baud_rate(target);

        delay_ms(500).await;

        // The first one or two commands after a rate change can be lost (seen on
        // the EG915N). Poll AT a few times, then prove the rate with a longer reply.
        let proven = self.answers(SWITCH_AT_ATTEMPTS).await
            && self
                .client
                .send(&general::IdentificationInformation)
                .await
                .is_ok_and(|info| Module::from_model(&info.model) == module);
        if !proven {
            log::error!(target: "quectel", "No answer at {target} baud, back to {current}");
            let _ = self.failed_baudrates.push(target);
            self.uart.set_baud_rate(current);
            self.baudrate_determined = None;
            return Err(Error::TimeOut);
        }
        log::debug!(target: "quectel","Baudrate negotiated to {target}");
        self.baudrate_determined = Some(target);

        // Now we're pretty sure the baudrates agree. We can persist the settings
        let cmd = general::StoreBaudrate;
        match self.client.send(&cmd).await {
            Ok(_) => log::info!(target: "quectel","Baudrate stored in modem"),
            // We can try again next power cycle.
            Err(err) => log::error!(target: "quectel","Failed to store baudrate: {err:?}"),
        }

        Ok(())
    }

    /// Turn on RTS/CTS for this power-on only. It is never stored with `AT&W`: firmware
    /// without flow control must still find a working module after a power cycle.
    /// Back to no flow control if the module stops answering. An answer here does not
    /// prove RTS: with RTS stuck off the EG915N still sends about 1 kB before it stops.
    /// [`Self::check_flow_control`] finds that case.
    async fn enable_flow_control(&mut self) {
        if let Err(err) = self
            .client
            .send(&set_flow_control(FlowControl::RtsCts))
            .await
        {
            log::warn!(target: "quectel", "AT+IFC refused: {err:?}");
            return;
        }
        self.uart.set_flow_control(true);
        if self.client.send(&general::AT).await.is_ok() {
            log::info!(target: "quectel", "RTS/CTS flow control on");
            self.flow_control = FlowControlState::On;
            return;
        }

        log::error!(target: "quectel", "No answer with RTS/CTS, back to no flow control");
        self.uart.set_flow_control(false);
        if let Err(err) = self.client.send(&set_flow_control(FlowControl::None)).await {
            log::error!(target: "quectel", "AT+IFC=0,0 failed: {err:?}");
        }
    }

    /// Find out if RTS/CTS silenced the module: it does not answer with flow control
    /// on, and does without it. Flow control then stays off until the MCU restarts.
    /// Without this check every reconnect would end in the same silence.
    ///
    /// Call before `AT+QPOWD`: a module that is off answers in neither state.
    async fn check_flow_control(&mut self) {
        if self.flow_control != FlowControlState::On || self.answers(FLOW_CONTROL_AT_ATTEMPTS).await
        {
            return;
        }

        self.uart.set_flow_control(false);
        self.flow_control = FlowControlState::Off;
        let host_side = self.answers(FLOW_CONTROL_AT_ATTEMPTS).await;
        // RTS only holds back what the module sends, so it can still read this. That helps
        // if the line is broken, and stays deasserted for the module in both host states.
        if let Err(err) = self.client.send(&set_flow_control(FlowControl::None)).await {
            log::warn!(target: "quectel", "AT+IFC=0,0 failed: {err:?}");
        }
        if !host_side && !self.answers(FLOW_CONTROL_AT_ATTEMPTS).await {
            log::warn!(target: "quectel", "No answer, with or without RTS/CTS");
            return;
        }

        log::error!(target: "quectel", "Module only answers without RTS/CTS: flow control stays off");
        self.flow_control = FlowControlState::Failed;
    }

    /// Whether the module answers one of `attempts` times `AT`
    async fn answers(&mut self, attempts: usize) -> bool {
        for _ in 0..attempts {
            if self.client.send(&general::AT).await.is_ok() {
                return true;
            }
        }
        false
    }

    async fn try_autodetect_apn(&mut self) {
        // Try to get IMSI from modem
        let cimi_resp = self.client.send(&general::CIMI).await;
        let imsi = match cimi_resp {
            Ok(ref response) => response.imsi_str(),
            Err(err) => Err(err),
        };

        self.apn = match imsi {
            // Fallback
            Err(err) => {
                log::warn!("Failed to detect IMSI: {err:?}. Trying fallback APN...");
                apn::FALLBACK
            }

            // Try to lookup APN from IMSI
            Ok(imsi) => match apn::lookup(imsi) {
                Ok(apn) => apn,
                Err(fallback) => {
                    log::warn!("Failed to lookup APN. Trying fallback APN...");
                    fallback
                }
            },
        };

        log::info!("Using APN '{}'", self.apn);
    }

    async fn ensure_provisioned(
        &mut self,
        filename: &str,
        reference_content: &[u8],
    ) -> Result<(), Error<atat::Error>> {
        if reference_content.is_empty() {
            log::debug!(target: "quectel","Skipping provisioning of {filename}: is empty");
            return Ok(()); // skip
        }
        // Check if file needs updating
        let mut offset = 0usize;
        let mut needs_update = false;
        while offset < reference_content.len() {
            if let Some(content) = &self.read_file_chunk(filename, MAX_FILE_CHUNK_LEN).await? {
                let end = offset + content.len();
                if end > reference_content.len() {
                    // Size mismatch
                    needs_update = true;
                    break;
                }
                let reference = &reference_content[offset..end];
                if content != reference {
                    needs_update = true;
                    break;
                }
                offset += content.len();
            } else {
                // End of file.
                if offset < reference_content.len() {
                    needs_update = true;
                }
                break;
            }
        }

        let _ = self.close_file().await;

        if needs_update {
            log::debug!(target: "quectel","Updating {filename}");
            let _ = self.delete_file(filename).await;
            self.upload_file(filename, reference_content).await?;
        } else {
            log::debug!(target: "quectel","{filename} is up to date");
        }

        Ok(())
    }

    pub async fn get_signal_quality(&mut self) -> Result<i16, Error<atat::Error>> {
        let cmd = general::GetSignalQuality;
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        Ok(resp.signal_strength())
    }

    pub async fn get_serving_cell(&mut self) -> Result<Option<CellInfo>, Error<atat::Error>> {
        let resp = self
            .client
            .send(&general::GetServingCell)
            .await
            .map_err(Error::Client)?;
        Ok(resp.cell)
    }

    pub async fn upload_file(
        &mut self,
        filename: &str,
        contents: &[u8],
    ) -> Result<(), Error<atat::Error>> {
        log::debug!(target: "quectel","Upload file: {}", filename);
        let filename = String::try_from(filename).map_err(|_| Error::Serialize)?;

        let cmd = file::UploadInit {
            filename,
            file_size: contents.len() as u32,
            timeout: 60,
        };
        log::debug!(target: "quectel","Wait for CONNECT");
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let upload_result: Upload = self
            .client
            .send_bytes(contents, 300_000)
            .await
            .map_err(Error::Client)?;
        if contents.len() != upload_result.size as usize {
            return Err(Error::Serialize);
        }

        log::debug!(target: "quectel","File upload done");

        Ok(())
    }

    /// Start downloading a file with a new https context.
    ///
    /// The file is fetched in slices of at most [DOWNLOAD_SLICE_LEN] bytes via HTTP range
    /// requests, as the modem storage cannot hold a complete firmware image. The first slice is
    /// stored in [TMP_FILE]; the next slice is fetched once the previous one is read out with
    /// [read_download_chunk](method@Self::read_download_chunk).
    pub async fn download_file(&mut self, url: &str) -> Result<(), Error<atat::Error>> {
        let cmd = http::ConfigContext::pdp(HTTP_CONTEXT);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Do not output HTTP response header.
        let cmd = http::ConfigResponseHeader::new(false);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Send our own request header, so that a range can be requested.
        let cmd = http::ConfigRequestHeader::new(true);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Configure PDP context
        let cmd = packetdomain::SetPDPContextDefinition {
            cid: HTTP_CONTEXT,
            pdp_type: String::try_from("IP").unwrap(),
            apn: String::try_from(self.apn).unwrap(),
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Check CREG
        let cmd = general::CREGQuery;
        let mut retries = 90;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","Network registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Check CEREG
        let cmd = general::CEREGQuery;
        let mut retries = 60;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","LTE registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Activate context
        let cmd = tcpip::ActivateContext { cid: HTTP_CONTEXT };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Set SSL context ID
        let cmd = http::ConfigContext::ssl(HTTP_CONTEXT);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Allow all SSL/TLS versions
        let cmd = ssl::SSLCFG::sslversion(HTTP_CONTEXT, 4);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Do not check server certificate
        let cmd = ssl::SSLCFG::seclevel(HTTP_CONTEXT, 0);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let cmd = ssl::SSLCFG::negotiatetime(HTTP_CONTEXT, HTTP_NEGOTIATE_TIME_S);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Allow all ciphersuites
        let cmd = ssl::SSLCFGCiphersuiteFixed1;
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let cmd = http::URL {
            url_length: url.len() as u16,
            timeout: 20,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        self.client
            .send_bytes::<NoResponse>(url.as_bytes(), 100)
            .await
            .map_err(Error::Client)?;

        log::debug!(target: "quectel","URL Ok");

        // Fetching into a storage without room for the slice fails with an unspecific
        // `+CME ERROR: 701` and no URC at all, so check up front.
        if let Some(free_size) = self.storage_free_space(TMP_FILE_STORAGE).await {
            log::debug!(target: "quectel","{TMP_FILE_STORAGE} free: {free_size} bytes, slice: {DOWNLOAD_SLICE_LEN}");
            if free_size < DOWNLOAD_SLICE_LEN {
                log::error!(target: "quectel","{TMP_FILE_STORAGE} has no room for a {DOWNLOAD_SLICE_LEN} byte slice");
                self.deactivate_http_context().await?;
                return Err(Error::MQTT("Download slice does not fit in storage"));
            }
        }

        self.download = Some(Download {
            url: String::try_from(url).map_err(|_| Error::Serialize)?,
            slice_offset: 0,
            slice_len: 0,
            slice_read: 0,
            complete: false,
        });

        self.fetch_slice_with_retry(0).await
    }

    /// Fetch the slice at `offset`, retrying a few times before giving up.
    async fn fetch_slice_with_retry(&mut self, offset: u32) -> Result<(), Error<atat::Error>> {
        let mut attempt = 1;
        loop {
            match self.fetch_slice(offset).await {
                Ok(()) => return Ok(()),
                Err(err) if attempt < SLICE_ATTEMPTS => {
                    log::warn!(target: "quectel","Fetching slice at {offset} failed (attempt {attempt}/{SLICE_ATTEMPTS}): {err:?}");
                    self.cancel_http_request().await;
                    self.discard_slice_file().await;
                    delay_ms(SLICE_RETRY_DELAY_MS).await;
                    attempt += 1;
                }
                Err(err) => {
                    log::error!(target: "quectel","Fetching slice at {offset} failed after {SLICE_ATTEMPTS} attempts: {err:?}");
                    return Err(err);
                }
            }
        }
    }

    /// Cancel the HTTP request in progress, also a GET that answered `CONNECT` too late and still
    /// waits for its header. The cancelled GET still reports `+QHTTPGET`, which is consumed here;
    /// otherwise the next GET would take it as its own result.
    async fn cancel_http_request(&mut self) {
        if let Err(err) = self.client.send(&http::Stop).await {
            log::debug!(target: "quectel","HTTP stop failed: {err:?}");
        }
        if let Some(urc) = self
            .inner_await_urc(UrcVariant::HTTPGet)
            .with_timeout_ms(HTTP_STOP_URC_WAIT_MS)
            .await
        {
            log::debug!(target: "quectel","Cancelled request reported {urc:?}");
        }
    }

    /// Fetch the slice of the download in progress that starts at `offset` and store it in
    /// [TMP_FILE].
    async fn fetch_slice(&mut self, offset: u32) -> Result<(), Error<atat::Error>> {
        let Some(download) = self.download.as_ref() else {
            return Err(Error::MQTT("No download in progress"));
        };
        let last_byte = offset + DOWNLOAD_SLICE_LEN - 1;

        let (host, path) = split_url(&download.url).ok_or(Error::Serialize)?;
        let mut header: String<MAX_REQUEST_HEADER_LEN> = String::new();
        write!(
            header,
            "GET {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Range: bytes={offset}-{last_byte}\r\n\
             Accept: */*\r\n\
             Connection: keep-alive\r\n\r\n"
        )
        .map_err(|_| Error::Serialize)?;

        let cmd = http::GETWithHeader {
            timeout: HTTP_RSP_TIME_S,
            header_length: header.len() as u16,
            input_time: GET_HEADER_INPUT_TIME_S,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        self.client
            .send_bytes::<NoResponse>(header.as_bytes(), 1000)
            .await
            .map_err(Error::Client)?;

        let slice_len = match self.await_urc(UrcVariant::HTTPGet).await {
            Some(Urc::HTTPGet(resp)) => match (resp.resp, resp.content_length) {
                // Partial content: the requested range.
                (Some(206), Some(slice_len)) => slice_len,
                // The whole file, so the server ignored our range request. Only acceptable
                // if it happens to fit in the first slice.
                (Some(200), Some(slice_len)) if offset == 0 && slice_len <= DOWNLOAD_SLICE_LEN => {
                    slice_len
                }
                (Some(200), Some(slice_len)) => {
                    log::error!(target: "quectel","Range not supported by server: got {slice_len} bytes for range {offset}-{last_byte}");
                    return Err(Error::MQTT("Range request not supported"));
                }
                // Range beyond the end of the file: we already have everything.
                (Some(416), _) => 0,
                (Some(code), _) => {
                    log::error!(target: "quectel","GET Error: {}", code);
                    return Err(Error::Serialize); // todo better error
                }
                (None, _) => {
                    log::error!(target: "quectel","GET Error: {}", resp.err);
                    return Err(Error::Serialize); // todo better error
                }
            },
            _ => {
                log::error!(target: "quectel","GET URC not received");
                return Err(Error::TimeOut);
            }
        };

        if slice_len == 0 {
            log::debug!(target: "quectel","Download complete at {offset} bytes");
        } else {
            let cmd = http::ReadFile {
                file_name: String::try_from(TMP_FILE).unwrap(),
                wait_time: HTTP_RSP_TIME_S,
            };

            let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
            log::debug!(target: "quectel","Read to file: {:?}", resp);

            match self.await_urc(UrcVariant::HTTPReadFile).await {
                Some(Urc::HTTPReadFile(resp)) if resp.err == 0 => {
                    log::debug!(target: "quectel","Slice {offset}..{} stored", offset + slice_len);
                }
                Some(Urc::HTTPReadFile(resp)) => {
                    log::error!(target: "quectel","Read to File Error: {:?}", resp);
                    return Err(Error::MQTT("Read to File failed"));
                }
                // The modem acknowledges the command with `OK` and only then reports failure as an
                // unsolicited `+CME ERROR`, which is not tied to any command and therefore only
                // visible in the AT log.
                _ => {
                    log::error!(target: "quectel","Read to File URC not received (check AT log for +CME ERROR)");
                    return Err(Error::TimeOut);
                }
            }
        }

        // Unwrap: checked at the start of this function.
        let download = self.download.as_mut().unwrap();
        download.slice_offset = offset;
        download.slice_len = slice_len;
        download.slice_read = 0;
        // A short slice means the server had nothing more to give.
        download.complete = slice_len < DOWNLOAD_SLICE_LEN;

        Ok(())
    }

    /// Read up to `len` bytes of the stored slice, retrying a few times before giving up.
    /// From the second retry on, the slice is fetched again.
    async fn read_slice_with_retry(
        &mut self,
        len: usize,
    ) -> Result<Vec<u8, MAX_FILE_CHUNK_LEN>, Error<atat::Error>> {
        let mut attempt = 1;
        loop {
            let err = match self.read_slice(len).await {
                Ok(part) => return Ok(part),
                Err(err) => err,
            };
            // Unwrap: read_slice fails before this point if no download is in progress.
            let download = self.download.as_ref().unwrap();
            let (offset, read) = (download.slice_offset, download.slice_read);
            if attempt == SLICE_ATTEMPTS {
                log::error!(target: "quectel","Reading slice at {offset}+{read} failed after {SLICE_ATTEMPTS} attempts: {err:?}");
                return Err(err);
            }
            log::warn!(target: "quectel","Reading slice at {offset}+{read} failed (attempt {attempt}/{SLICE_ATTEMPTS}): {err:?}");

            // Let a broken read run out before talking to the modem again.
            delay_ms(500).await;
            let _ = self.close_file().await;
            if attempt > 1 {
                self.discard_slice_file().await;
                self.fetch_slice_with_retry(offset).await?;
                // Unwrap: fetch_slice_with_retry keeps the download.
                self.download.as_mut().unwrap().slice_read = read;
            }
            attempt += 1;
        }
    }

    /// Read up to `len` bytes of the stored slice, from where the previous read ended.
    async fn read_slice(
        &mut self,
        len: usize,
    ) -> Result<Vec<u8, MAX_FILE_CHUNK_LEN>, Error<atat::Error>> {
        let Some(download) = self.download.as_ref() else {
            return Err(Error::MQTT("No download in progress"));
        };
        let position = download.slice_read;

        let handle = match self.file_handle {
            Some(handle) => handle,
            None => {
                let filename = String::try_from(TMP_FILE).unwrap();
                let resp = self
                    .client
                    .send(&file::Open { filename, mode: 0 })
                    .await
                    .map_err(Error::Client)?;
                self.file_handle = Some(resp.handle);
                self.client
                    .send(&file::Seek {
                        handle: resp.handle,
                        offset: position,
                        position: 0,
                    })
                    .await
                    .map_err(Error::Client)?;
                resp.handle
            }
        };

        let resp = self
            .client
            .send(&file::Read {
                handle,
                len: len as u32,
            })
            .await
            .map_err(Error::Client)?;
        let n = resp.bytes.len().min(len);
        if n == 0 {
            return Err(Error::MQTT("Slice ended early"));
        }
        let mut part = Vec::new();
        // Unwrap: `len` is at most MAX_FILE_CHUNK_LEN, checked by the caller.
        part.extend_from_slice(&resp.bytes[..n]).unwrap();
        // Unwrap: checked at the start of this function.
        self.download.as_mut().unwrap().slice_read += n as u32;
        Ok(part)
    }

    /// Read the next chunk of the download in progress, fetching a new slice when the
    /// current one is fully read. Returns an empty chunk when the whole file is read.
    async fn read_download_chunk(
        &mut self,
        chunk_size: usize,
    ) -> Result<Vec<u8, MAX_FILE_CHUNK_LEN>, Error<atat::Error>> {
        let mut chunk = Vec::new();

        // Chunks must be filled up across slice boundaries: the caller relies on every chunk
        // but the last one having the requested size.
        while chunk.len() < chunk_size {
            let Some(download) = self.download.as_ref() else {
                break;
            };
            let remaining = download.slice_remaining();
            if remaining == 0 {
                if download.complete {
                    break;
                }
                // Slice fully read: discard it to make room for the next one.
                let next = download.slice_offset + download.slice_len;
                self.discard_slice_file().await;
                self.fetch_slice_with_retry(next).await?;
                continue;
            }

            let len = (chunk_size - chunk.len()).min(remaining as usize);
            let part = self.read_slice_with_retry(len).await?;
            // Unwrap: never more than the requested `len` bytes.
            chunk.extend_from_slice(&part).unwrap();
        }

        Ok(chunk)
    }

    /// Close and delete [TMP_FILE]. Failures are only logged: if the file is left behind, storing
    /// the next slice fails and is retried.
    async fn discard_slice_file(&mut self) {
        let _ = self.close_file().await;
        if let Err(err) = self.delete_file(TMP_FILE).await {
            log::debug!(target: "quectel","Delete {TMP_FILE} failed: {err:?}");
        }
    }

    /// Clean up after a download, successful or not.
    async fn finish_download(&mut self) {
        if self.download.take().is_some() {
            self.discard_slice_file().await;
        }
        let _ = self.deactivate_http_context().await;
    }

    /// Free space in bytes of the given modem storage ("UFS", "RAM", "SD"),
    /// or None if the modem does not report it.
    async fn storage_free_space(&mut self, storage: &str) -> Option<u32> {
        let cmd = file::Space {
            pattern: String::try_from(storage).ok()?,
        };
        match self.client.send(&cmd).await {
            Ok(space) => Some(space.free_size),
            Err(err) => {
                log::warn!(target: "quectel","Failed to query {storage} space: {err:?}");
                None
            }
        }
    }

    async fn deactivate_http_context(&mut self) -> Result<(), Error<atat::Error>> {
        self.client
            .send(&tcpip::DeactivateContext { cid: HTTP_CONTEXT })
            .await
            .map(|_| ())
            .map_err(|err| {
                log::error!(target: "quectel","Failed to deactivate context: {err:?}");
                Error::MQTT("Deactivate Context")
            })
    }

    /// Read a file chunk from the modem filesystem.
    /// Opens the file if it is not already open.
    /// Subsequent calls will read from the same file from the next offset.
    /// File should be closed manually by calling `close_file()`
    async fn read_file_chunk(
        &mut self,
        filename: &str,
        chunk_size: usize,
    ) -> Result<Option<Vec<u8, MAX_FILE_CHUNK_LEN>>, Error<atat::Error>> {
        if chunk_size > MAX_FILE_CHUNK_LEN {
            return Err(Error::Serialize); // todo wrong error variant
        }
        if self.file_handle.is_none() {
            let filename = String::try_from(filename).map_err(|_| Error::Serialize)?;
            let cmd = file::Open { filename, mode: 0 };
            let resp = self.client.send(&cmd).await.map_err(Error::Client)?; // Todo FileNotFound error
            self.file_handle = Some(resp.handle);
            log::debug!(target: "quectel","File open OK");

            let cmd = file::Seek {
                handle: resp.handle,
                offset: 0,
                position: 0,
            };
            self.client.send(&cmd).await.map_err(Error::Client)?;
            log::debug!(target: "quectel","File seek OK");
        }

        // If we have a file_handle we assume the file is open.
        if let Some(handle) = self.file_handle {
            let cmd = file::Read {
                handle,
                len: chunk_size as u32,
            };

            match self.client.send(&cmd).await {
                Ok(resp) if resp.bytes.is_empty() => return Ok(None),
                Ok(resp) => {
                    log::debug!(target: "quectel","File read OK: {:?}", resp.bytes.len());
                    let mut new_vec = Vec::new();
                    // Todo: We cannot into() the bytes because of an old version of heapless-bytes
                    // See https://github.com/ycrypto/heapless-bytes/pull/3.
                    let n = resp.bytes.len().min(chunk_size);
                    // Unwrap: We know it will fit as the length was checked.
                    new_vec.extend_from_slice(&resp.bytes[..n]).unwrap();
                    return Ok(Some(new_vec));
                }
                Err(_err) => return Ok(None),
            }
        }

        Ok(None)
    }

    /// Close the currently opened file. Error is file does not exist.
    async fn close_file(&mut self) -> Result<(), Error<atat::Error>> {
        if let Some(handle) = self.file_handle.take() {
            let cmd = file::Close { handle };
            self.client.send(&cmd).await.map_err(Error::Client)?;
        }
        Ok(())
    }

    /// Deletes a file. NB: File must be closed.
    async fn delete_file(&mut self, filename: &str) -> Result<(), Error<atat::Error>> {
        log::debug!(target: "quectel","Delete file: {}", filename);
        let filename = String::try_from(filename).map_err(|_| Error::Serialize)?;
        let cmd = file::Delete { filename };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        Ok(())
    }

    pub async fn test_http_get(&mut self) -> Result<(), Error<atat::Error>> {
        log::debug!(target: "quectel","Start http commands");
        let cmd = http::ConfigContext::pdp(1);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let cmd = http::ConfigResponseHeader::new(true);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Configure PDP context
        let cmd = packetdomain::SetPDPContextDefinition {
            cid: HTTP_CONTEXT,
            pdp_type: String::try_from("IP").unwrap(),
            apn: String::try_from(self.apn).unwrap(),
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Check CREG
        let cmd = general::CREGQuery;
        let mut retries = 90;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","Network registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Check CEREG
        let cmd = general::CEREGQuery;
        let mut retries = 60;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","LTE registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Activate context
        let cmd = tcpip::ActivateContext { cid: HTTP_CONTEXT };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // AT+QSSLCFG="seclevel",1,0
        let cmd = ssl::SSLCFG::seclevel(HTTP_CONTEXT, 0);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // AT+QSSLCFG="ciphersuite",1,0xFFFF
        let cmd = ssl::SSLCFGCiphersuiteFixed1;
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // AT+QSSLCFG="seclevel"
        let cmd = ssl::SSLCFG::seclevel(HTTP_CONTEXT, 0);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        //
        let cmd = ssl::SSLCFG::sslversion(HTTP_CONTEXT, 1);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let url: String<20> = String::try_from("https://jitter.nl").unwrap();
        let cmd = http::URL {
            url_length: url.len() as u16,
            timeout: 20,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // wait for connect
        // Send url data.
        self.client
            .send_bytes::<NoResponse>(url.as_bytes(), 100)
            .await
            .map_err(Error::Client)?;

        log::debug!(target: "quectel","URL Ok");

        let cmd = http::GET { timeout: 10 };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        if let Some(Urc::HTTPGet(resp)) = self.await_urc(UrcVariant::HTTPGet).await {
            if resp.err == 0 {
                log::debug!(target: "quectel","GET Ok: {:?}", resp);
            } else {
                log::error!(target: "quectel","GET Error: {:?}", resp);
            }
        } else {
            log::error!(target: "quectel","GET URC not received");
        }

        let cmd = http::ReadFile {
            file_name: String::try_from("RAM:testget.txt").unwrap(),
            wait_time: 10,
        };

        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","Read to file: {:?}", resp);

        if let Some(Urc::HTTPReadFile(resp)) = self.await_urc(UrcVariant::HTTPReadFile).await {
            if resp.err == 0 {
                log::debug!(target: "quectel","Read to File Ok: {:?}", resp);
            } else {
                log::error!(target: "quectel","Read to File Error: {:?}", resp);
            }
        } else {
            log::error!(target: "quectel","Read to File URC not received");
        }

        let cmd = file::List {
            pattern: String::try_from("RAM:testget.txt").unwrap(),
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File list: {:?}", resp);

        log::debug!(target: "quectel","Demo done!");

        Ok(())
    }

    pub async fn test_read_file(&mut self) -> Result<(), Error<atat::Error>> {
        log::debug!(target: "quectel","Start file commands");

        delay_ms(3000).await;

        let cmd = file::Space {
            pattern: String::try_from("UFS").unwrap(),
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","UFS: {:?}", resp);

        let cmd = file::Space {
            pattern: String::try_from("RAM").unwrap(),
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","RAM: {:?}", resp);

        let cmd = file::List {
            pattern: String::try_from(CLIENT_CERT_FILE).unwrap(),
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File list: {:?}", resp);

        let file_size = resp.file_size;

        let cmd = file::Open {
            filename: String::try_from(CLIENT_CERT_FILE).unwrap(),
            mode: 0,
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        let file_id = resp.handle;
        log::debug!(target: "quectel","File open OK");

        let cmd = file::Seek {
            handle: file_id,
            offset: 0,
            position: 0,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File seek OK");

        // Read file in chunk of max 1000 bytes.
        let mut remaining_file_size = file_size;
        while remaining_file_size > 0 {
            let chunk_size = 1000;
            let cmd = file::Read {
                handle: file_id,
                len: chunk_size,
            };

            let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
            log::debug!(target: "quectel","File read OK: {:?}", resp.bytes.len());

            remaining_file_size = remaining_file_size.saturating_sub(resp.bytes.len() as u32);
            if remaining_file_size == 1 && resp.bytes.len() < chunk_size as usize {
                log::debug!(target: "quectel","Remaining file size: {}", remaining_file_size);
                break; // we are done
            }
        }

        let cmd = file::Close { handle: file_id };

        self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File close OK");

        // Upload a new file

        // First try delete

        log::debug!(target: "quectel","Prepare file upload");
        let cmd = file::Delete {
            filename: String::try_from("UFS:test_file.txt").unwrap(),
        };
        self.client.send(&cmd).await.ok();

        let cmd = file::UploadInit {
            filename: String::try_from("UFS:test_file.txt").unwrap(),
            file_size: TEST_FILE.len() as u32,
            timeout: 60,
        };
        log::debug!(target: "quectel","Wait for CONNECT");
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let upload_result: Upload = self
            .client
            .send_bytes(TEST_FILE.as_bytes(), 300_000)
            .await
            .map_err(Error::Client)?;
        if TEST_FILE.len() != upload_result.size as usize {
            return Err(Error::Serialize);
        }
        log::debug!(target: "quectel","File upload done");

        let cmd = file::Open {
            filename: String::try_from("UFS:test_file.txt").unwrap(),
            mode: 0,
        };
        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        let file_id = resp.handle;
        log::debug!(target: "quectel","File open OK");

        let cmd = file::Seek {
            handle: file_id,
            offset: 0,
            position: 0,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File seek OK");

        let cmd = file::Read {
            handle: file_id,
            len: 100,
        };

        let resp = self.client.send(&cmd).await.map_err(Error::Client)?;
        log::debug!(target: "quectel","File read OK: {:?}", resp);

        Ok(())
    }

    pub async fn connect(
        &mut self,
        _client_id: &str,
        will: Will,
    ) -> Result<(), Error<atat::Error>> {
        let cmd = packetdomain::SetPDPContextDefinition {
            cid: MQTT_CONTEXT,
            pdp_type: String::try_from("IP").unwrap(),
            apn: String::try_from(self.apn).unwrap(),
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Check CREG
        let cmd = general::CREGQuery;
        let mut retries = 90;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","Network registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Check CEREG
        let cmd = general::CEREGQuery;
        let mut retries = 60;
        while retries > 0 {
            match self.client.send(&cmd).await {
                Ok(resp) if resp.stat == 1 || resp.stat == 5 => {
                    log::debug!(target: "quectel","LTE registered");
                    break;
                }
                _ => {
                    retries -= 1;
                    delay_ms(1000).await;
                }
            };
        }

        // Activate context
        let cmd = tcpip::ActivateContext { cid: MQTT_CONTEXT };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let cmd = mqtt::ConfigRecvMode::new(MQTT_CONTEXT, 1, Some(1));
        self.client.send(&cmd).await.map_err(Error::Client)?;

        if self.config.use_tls {
            self.setup_tls().await?;
        }

        // Set up the will, not retained: Online/Offline are published unretained too,
        // so a retained will would stay on the broker as stale state.
        let cmd = mqtt::ConfigWill::new(MQTT_CONTEXT, 1, 1, 0, will.topic, will.payload);
        if let Err(err) = self.client.send(&cmd).await.map_err(Error::Client) {
            log::error!(target: "quectel","Failed to set will: {err:?}");
        }

        self.connect_mqtt(true).await
    }

    pub async fn subscribe(
        &mut self,
        topic: String<{ MAX_TOPIC_LEN }>,
    ) -> Result<(), Error<atat::Error>> {
        let msg_id = self.tx_msg_id();
        let cmd = mqtt::Subscribe {
            client_idx: MQTT_CONTEXT,
            msg_id,
            topic: topic.clone(),
            qos: 2,
        };

        self.client.send(&cmd).await.map_err(Error::Client)?;

        let result = self
            .await_acked_with_timeout(UrcVariant::MQTTSubscribe, msg_id, Error::MQTT("Subscribe"))
            .await;
        match &result {
            Ok(_) => log::debug!(target: "quectel","Subscribed to {topic}"),
            Err(err) => log::error!(target: "quectel","Failed to subscribe: {err:?}"),
        }
        result
    }

    pub async fn unsubscribe(
        &mut self,
        topic: String<{ MAX_TOPIC_LEN }>,
    ) -> Result<(), Error<atat::Error>> {
        let msg_id = self.tx_msg_id();
        let cmd = mqtt::Unsubscribe {
            client_idx: MQTT_CONTEXT,
            msg_id,
            topic: topic.clone(),
        };

        self.client.send(&cmd).await.map_err(Error::Client)?;

        let result = self
            .await_acked_with_timeout(
                UrcVariant::MQTTUnsubscribe,
                msg_id,
                Error::MQTT("Unsubscribe"),
            )
            .await;
        match &result {
            Ok(_) => log::debug!(target: "quectel","Unsubscribed to {topic}"),
            Err(err) => log::error!(target: "quectel","Failed to unsubscribe: {err:?}"),
        }
        result
    }

    pub async fn publish(
        &mut self,
        topic: String<{ MAX_TOPIC_LEN }>,
        message: &[u8],
    ) -> Result<(), Error<atat::Error>> {
        let msg_id = self.tx_msg_id();
        let cmd = mqtt::PublishPrepare {
            client_idx: MQTT_CONTEXT,
            msg_id,
            qos: 1,
            retain: 0,
            topic: topic.clone(),
            msg_len: message.len() as u16,
        };

        if message.len() > MAX_MESSAGE_LEN {
            log::error!(
                "Cannot publish {}-byte message: exceeds maximum of {}!",
                message.len(),
                MAX_MESSAGE_LEN
            );
            return Err(Error::Serialize);
        }

        self.client.send(&cmd).await.map_err(Error::Client)?;

        // Wait for prompt: handled by atat.

        // Send data directly as slice
        self.client
            .send_bytes::<NoResponse>(message, 3000)
            .await
            .map_err(Error::Client)?;

        // Wait untill mesasge is acked by broker
        let result = self
            .await_acked_with_timeout(UrcVariant::MQTTPublish, msg_id, Error::MQTT("Publish"))
            .await;
        match &result {
            Ok(_) => log::debug!(target: "quectel","Mqtt published to {topic:?}"),
            Err(err) => log::error!(target: "quectel","Failed to publish: {err:?}"),
        }
        result
    }

    async fn connect_mqtt(&mut self, clean_session: bool) -> Result<(), Error<atat::Error>> {
        self.packets_missed = false;
        self.last_rx_msg_id = 0;

        let cmd = mqtt::ConfigSession::new(MQTT_CONTEXT, clean_session);

        self.client.send(&cmd).await.map_err(Error::Client)?;

        // All config should happen before Open.
        let cmd = mqtt::Open {
            client_idx: MQTT_CONTEXT,
            host_name: String::try_from(self.config.host).unwrap(),
            port: self.config.port,
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        if let Some(Urc::MQTTOpen(resp)) = self.await_urc(UrcVariant::MQTTOpen).await {
            match resp.parse() {
                mqtt::urc::MQTTOpenResult::Success => {}
                err => {
                    log::error!(target: "quectel","Error during MQTTOpen: {err:?}");
                    return Err(Error::MQTT("Open"));
                }
            }
        } else {
            return Err(Error::TimeOut);
        }

        let cmd = mqtt::Connect {
            client_idx: MQTT_CONTEXT,
            // Client id is determined by the certificate.
            mqtt_client_id: String::try_from("placeholder").unwrap(),
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        if let Some(Urc::MQTTConnect(resp)) = self.await_urc(UrcVariant::MQTTConnect).await {
            match resp.parse() {
                mqtt::urc::MQTTConnectResult::Accepted => {
                    log::debug!(target: "quectel","Mqtt connected");
                    Ok(())
                }
                err => {
                    log::error!(target: "quectel","Failed to connect mqtt: {err:?}");
                    Err(Error::MQTT("Connect"))
                }
            }
        } else {
            Err(Error::TimeOut)
        }
    }

    async fn disconnect_mqtt(&mut self) -> Result<(), Error<atat::Error>> {
        let cmd = mqtt::Disconnect {
            client_idx: MQTT_CONTEXT,
        };

        // Try to send MQTT disconnect. Note that even if this fails, we still continue to try and close the TCP connection
        match self.client.send(&cmd).await {
            Ok(_) => {
                if let Some(Urc::MQTTDisconnect(resp)) =
                    self.await_urc(UrcVariant::MQTTDisconnect).await
                {
                    match resp.parse() {
                        mqtt::urc::MQTTResult::Success => {}
                        mqtt::urc::MQTTResult::Failed => {
                            log::error!(target: "quectel","Mqtt disconnect failed (urc)")
                        }
                    }
                } else {
                    log::error!(target: "quectel","Mqtt disconnect failed (urc timeout)")
                }
            }
            Err(err) => log::error!(target: "quectel","Error mqtt disconnect: {err:?}"),
        };

        // Try to close MQTT TCP connection, just in case (after MQTT disconnect the connection is often already closed)

        match self
            .client
            .send(&mqtt::Close {
                client_idx: MQTT_CONTEXT,
            })
            .await
        {
            Ok(_) => {
                if let Some(Urc::MQTTClose(resp)) = self.await_urc(UrcVariant::MQTTClose).await {
                    match resp.parse() {
                        mqtt::urc::MQTTResult::Success => {}
                        mqtt::urc::MQTTResult::Failed => {
                            log::warn!(target: "quectel","MQTT close failed: unexpected result")
                        }
                    }
                } else {
                    log::warn!(target: "quectel","MQTT close failed: timeout")
                }
            }
            Err(_) => {
                log::warn!(target: "quectel","MQTT close failed")
            }
        }

        Ok(())
    }

    /// Try to disconnect from the MQTT broker & close the PDP context
    ///
    /// If this fails, the function returns an error. Note that such error
    /// does not imply that the network is still connected.
    pub async fn disconnect(&mut self) -> Result<(), Error<atat::Error>> {
        self.check_flow_control().await;
        self.disconnect_mqtt().await.ok();

        // Try to deactivate the PDP context
        self.client
            .send(&tcpip::DeactivateContext { cid: MQTT_CONTEXT })
            .await
            .map(|_| ())
            .map_err(|err| {
                log::error!(target: "quectel","Failed to deactivate context: {err:?}");
                Error::MQTT("Deactivate Context")
            })
    }

    /// Turns off the modem
    ///
    /// Note: after this, it is best to construct a new EC25 instance before re-initializing.
    /// There may be residual state that is not properly reset such as in the QuectelBackend..
    pub async fn deinitialize(&mut self) {
        self.check_flow_control().await;

        // Quectel: after AT+QPOWD send nothing else, wait for POWERED DOWN, then
        // 3 s more. Cut the supply anyway after 65 s.
        let started = now();
        let elapsed_ms = || (now().micros_since(&started) / 1000) as u32;

        let mut silent = 0;
        let mut off = false;
        let accepted = loop {
            match self.client.send(&general::PowerDown::new()).await {
                Ok(_) => break true,
                Err(atat::Error::Timeout) => silent += 1,
                Err(e) => {
                    log::debug!(target: "quectel","PowerDown refused, retrying: {e:?}");
                    silent = 0;
                }
            }
            if silent >= POWERDOWN_SILENT_ATTEMPTS
                || elapsed_ms() + POWERDOWN_RETRY_MS > POWERDOWN_LIMIT_MS
            {
                break false;
            }
            // The OK can get lost while the module already powers down. Its URC
            // then still says so.
            let urc = self
                .inner_await_urc(UrcVariant::ModemOff)
                .with_timeout_ms(POWERDOWN_RETRY_MS)
                .await;
            if urc.is_some() {
                log::debug!(target: "quectel","POWERED DOWN without an OK to AT+QPOWD");
                off = true;
                break true;
            }
        };

        if accepted {
            log::debug!(target: "quectel","Send PowerDown OK");
            if !off {
                let remaining_ms = POWERDOWN_LIMIT_MS.saturating_sub(elapsed_ms());
                off = self
                    .inner_await_urc(UrcVariant::ModemOff)
                    .with_timeout_ms(remaining_ms)
                    .await
                    .is_some();
            }
            if off {
                log::debug!(target: "quectel","Modem is off!");
                delay_ms(POWERED_DOWN_SETTLE_MS).await;
            } else {
                log::warn!(target: "quectel","Failed to detect modem off");
            }
        } else {
            log::error!(target: "quectel","Send PowerDown Failed");
        }

        // Suspend UART before modem power down
        self.uart.suspend();

        self.power.power_off();
        log::debug!(target: "quectel","Modem fully powered down!");

        // Flush queues. Note that we cant control the QuectelBackend, which might still contain half-parsed stuff...
        while self.urc_subscription.try_next_message().is_some() {}
        while self.unexpected_urc_queue.dequeue().is_some() {}
    }

    /// Power the modem on, unless it is on already. True if it is booting now.
    async fn turn_on(&mut self) -> bool {
        // Already turned on? Make sure uart is resumend and skip the rest
        if self.power.is_powered() {
            self.uart.resume();
            return false;
        }
        log::debug!(target: "quectel","Turning on modem...");

        // Start probing at the rate the module answered at last: the one it has stored
        self.uart
            .set_baud_rate(self.baudrate_determined.unwrap_or(DEFAULT_BAUDRATE));

        // Power-on pin sequence, including settling delays before resuming UART:
        // we want to be sure the modem is powered before we set TX high.

        // If this delay ever gives issues in the future, we could split resume into two stages:
        // resume_rx(), then enable modem, then resume_tx().
        self.power.power_on().await;
        self.uart.resume();

        true
    }

    async fn setup_tls(&mut self) -> Result<(), Error<atat::Error>> {
        // Activate context
        let cmd = packetdomain::SetPDPContextDefinition {
            cid: TLS_CONTEXT,
            pdp_type: String::try_from("IP").unwrap(),
            apn: String::try_from(self.apn).unwrap(),
        };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        let cmd = tcpip::ActivateContext { cid: TLS_CONTEXT };
        self.client.send(&cmd).await.map_err(Error::Client)?;

        // AT+QMTCFG="SSL",1,1,2
        let cmd = mqtt::ConfigSSL::new(MQTT_CONTEXT, 1, Some(TLS_CONTEXT));
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="cacert",2,"UFS:cacert.pem"
        let cmd = ssl::SSLCFGFile::cacert(TLS_CONTEXT, String::try_from(CA_FILE).unwrap());
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="clientcert",2,"UFS:client.crt"
        let cmd =
            ssl::SSLCFGFile::clientcert(TLS_CONTEXT, String::try_from(CLIENT_CERT_FILE).unwrap());
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="clientkey",2,"UFS:client.key"
        let cmd =
            ssl::SSLCFGFile::clientkey(TLS_CONTEXT, String::try_from(CLIENT_KEY_FILE).unwrap());
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="seclevel",2,2
        let cmd = ssl::SSLCFG::seclevel(TLS_CONTEXT, 2);
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="sslversion",2,3
        let cmd = ssl::SSLCFG::sslversion(TLS_CONTEXT, 3);
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="ciphersuite",2,0xFFFF
        // let cmd = ssl::SSLCFGCiphersuite::new(TLS_CONTEXT, 0xFFFF);
        let cmd = ssl::SSLCFGCiphersuiteFixed;
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="ignorelocaltime",2,1
        let cmd = ssl::SSLCFG::ignorelocaltime(TLS_CONTEXT, 1);
        self.client.send(&cmd).await.map_err(Error::Client)?;
        // AT+QSSLCFG="negotiatetime",2,60
        let cmd = ssl::SSLCFG::negotiatetime(TLS_CONTEXT, MQTT_NEGOTIATE_TIME_S);
        self.client.send(&cmd).await.map_err(Error::Client)?;

        Ok(())
    }

    fn unexpected_urc(&mut self, urc: Urc) {
        if let Err(_err) = self.unexpected_urc_queue.enqueue(urc) {
            log::error!(target: "quectel","URC queue overflow");
        }
    }

    /// Await URC untill variant-specific timeout
    async fn await_urc(&mut self, variant: UrcVariant) -> Option<Urc> {
        let timeout = variant.timeout();
        self.inner_await_urc(variant).with_timeout_ms(timeout).await
    }

    /// await URC forever (no timeout)
    async fn inner_await_urc(&mut self, variant: UrcVariant) -> Urc {
        loop {
            let urc = self.urc_subscription.next_message_pure().await;

            if urc.variant() == variant {
                return urc;
            } else {
                self.unexpected_urc(urc);
            }
        }
    }

    async fn await_acked_with_timeout(
        &mut self,
        variant: UrcVariant,
        expected_msg_id: u16,
        default_error: Error<atat::Error>,
    ) -> Result<(), Error<atat::Error>> {
        // Build a future that waits for and parses the expected URC
        let fut = async {
            loop {
                let packet_result = match self.inner_await_urc(variant).await {
                    Urc::MQTTSubscribe(msg) => msg.parse_packet_result(expected_msg_id),
                    Urc::MQTTUnsubscribe(msg) => msg.parse_packet_result(expected_msg_id),
                    Urc::MQTTPublish(msg) => msg.parse_packet_result(expected_msg_id),

                    // This method only makes sense for MQTT sub/unsub/publish. Other variants do not implement MQTTAck
                    _other => break Err(Error::Client(atat::Error::Custom)),
                };
                match packet_result {
                    // Success: publish is acked (by broker for QOS>0)
                    Ok(mqtt::urc::MQTTPacketResult::Success) => {
                        break Ok(());
                    }

                    // Fail: publish definitely failed
                    Ok(_err) => {
                        break Err(default_error);
                    }

                    // Retransmission: modem is trying again. We don't have to do anything here.
                    // Retransmission URC alwasy have msg_id 0 which will mismatch (as 0 is not valid for normal use in QOS>0)
                    // (this is because msg_id is normally set by broker but on retransmission it is made up by the modem instead)
                    Err(mqtt::urc::MQTTPacketResult::Retransmission) => {
                        log::warn!(target: "quectel","Retransmission");
                        // Modem will automatically retransmit and send another URC later
                    }

                    // Mismatching msg_id: ignore. This typically happens after a retransmission where the old msg_id was acked multiple times
                    Err(unexpected) => {
                        log::debug!("Ignore {unexpected:?} (mismatching message id)")
                    }
                }
            }
        };

        // Run the future with a timeout
        match fut.with_timeout_ms(variant.timeout()).await {
            Some(res) => res,
            None => Err(Error::TimeOut),
        }
    }

    /// Read mqtt message from a slot with index `recv_id`.
    async fn read_message(&mut self, recv_id: u8) -> Result<MQTTReceive, Error<atat::Error>> {
        if recv_id == 4 {
            // We might have missed packets as slot 4 (of 0-4) is used.
            self.packets_missed = true;
            log::debug!(target: "quectel","Missed packets: slot 4");
        }
        let cmd = mqtt::Receive {
            client_idx: MQTT_CONTEXT,
            recv_id: Some(recv_id),
        };
        let res = self.client.send(&cmd).await.map_err(Error::Client)?;
        Ok(res)
    }

    async fn handle_urc(&mut self) -> Result<Event, ()> {
        let Some(urc) = self.urc.take() else {
            return Err(());
        };
        match urc {
            Urc::MQTTReceive(urc) => match self.read_message(urc.recv_id).await {
                Ok(message) => {
                    log::debug!(target: "quectel","MQTT message on: {:?}", message.topic);
                    // If last_rx_msg_id == 0 we do not check to prevent false positives.
                    if self.last_rx_msg_id > 0 && (message.msg_id > self.last_rx_msg_id + 1) {
                        log::debug!(target: "quectel",
                            "Missed packets: {} > {}",
                            message.msg_id,
                            self.last_rx_msg_id + 1
                        );
                        // This causes too many false positives.
                        // self.packets_missed = true;
                    }
                    self.last_rx_msg_id = message.msg_id;

                    Ok(Event::ReceivedMessage(message.into()))
                }
                Err(err) => {
                    log::error!(target: "quectel","Failed to read message: {err:?}");
                    Err(())
                }
            },
            Urc::MQTTStatus(status) => match status.parse() {
                mqtt::urc::MQTTStatusResult::ConnectionClosed => Ok(Event::Disconnected),
                stat => {
                    log::warn!(target: "quectel","MQTT status: {stat:?}");
                    Err(())
                }
            },
            Urc::QIURC(res) => {
                log::warn!(target: "quectel","Received unexpected tcp URC: {:?}", res);
                Err(())
            }
            Urc::CREG(creg) => {
                log::debug!(target: "quectel","Got creg status: {creg:?}");
                Err(())
            }
            Urc::EREG(creg) => {
                log::debug!(target: "quectel","Got ereg status: {creg:?}");
                Err(())
            }
            Urc::MQTTOpen(_)
            | Urc::MQTTClose(_)
            | Urc::MQTTConnect(_)
            | Urc::MQTTDisconnect(_)
            | Urc::MQTTSubscribe(_)
            | Urc::MQTTUnsubscribe(_)
            | Urc::MQTTPublish(_)
            | Urc::ModemReady
            | Urc::ModemOff
            | Urc::HTTPGet(_)
            | Urc::HTTPReadFile(_) => Err(()),
        }
    }

    /// Generate the next message id for transmitting
    fn tx_msg_id(&mut self) -> u16 {
        // Wrapping add, skipping 0 (zero is reserved in MQTT)
        let next_id = match self.next_tx_msg_id {
            u16::MAX => 1,
            msg_id => msg_id + 1,
        };
        self.next_tx_msg_id = next_id;
        next_id
    }
}

impl<R: Read + ErrorReport + Suspendable> QuectelBackend<R> {
    /// Reads and processes incoming data over uart.
    pub async fn read_incoming(&mut self) {
        loop {
            let buf = self.ingress.write_buf();
            let partial = buf.len() < INGRESS_BUF_SIZE;
            let read = self.rx.read(buf);
            let result = if partial {
                let Some(result) = read.with_timeout_ms(PARTIAL_RESPONSE_MS).await else {
                    log::debug!(target: "quectel","Drop a partial response");
                    self.ingress.clear();
                    continue;
                };
                result
            } else {
                read.await
            };
            match result {
                Ok(num_read) => {
                    if num_read > 0 {
                        self.ingress.advance(num_read).await;
                    }
                }
                Err(err) => {
                    log::debug!(target: "quectel","Uart read error: {err:?}");
                    if self.rx.error_occurred() {
                        ERROR_OCCURRED.store(true, Ordering::Relaxed);
                        self.ingress.clear();
                        self.rx.reset_error();
                    }
                    if self.rx.is_suspended() {
                        log::debug!(target: "quectel","modem_rx wait for resume");
                        self.rx.await_resume().await;
                        log::debug!(target: "quectel","modem_rx resumed");
                    }
                }
            }
        }
    }
}

/// `AT+IFC` with the same method for both directions
fn set_flow_control(method: FlowControl) -> general::SetFlowControl {
    general::SetFlowControl {
        dce_by_dte: method,
        dte_by_dce: method,
    }
}

impl<W, R, V, U> MqttClient for Quectel<W, R, V, U>
where
    W: Write,
    R: Read + ErrorReport + Suspendable,
    V: ModemPower,
    U: Suspend + BaudRateControl,
{
    type ClientError = atat::Error;
    type PollError = ();

    /// Connect and get ready
    async fn connect(
        &mut self,
        client_id: &str,
        will: Will,
    ) -> Result<(), Error<Self::ClientError>> {
        self.initialize().await?;
        self.connect(client_id, will).await
    }

    async fn disconnect(&mut self) -> Result<(), Error<Self::ClientError>> {
        self.disconnect().await.ok();
        self.deinitialize().await;
        Ok(())
    }

    async fn reconnect(&mut self) -> Result<(), Error<Self::ClientError>> {
        self.disconnect_mqtt().await?;
        self.connect_mqtt(false).await
    }

    async fn subscribe(
        &mut self,
        topic_name: heapless::String<{ MAX_TOPIC_LEN }>,
    ) -> Result<(), Error<Self::ClientError>> {
        self.subscribe(topic_name).await
    }

    async fn unsubscribe(
        &mut self,
        topic_name: heapless::String<{ MAX_TOPIC_LEN }>,
    ) -> Result<(), Error<Self::ClientError>> {
        self.unsubscribe(topic_name).await
    }

    async fn publish(
        &mut self,
        topic_name: heapless::String<{ MAX_TOPIC_LEN }>,
        message: &[u8],
    ) -> Result<(), Error<Self::ClientError>> {
        self.publish(topic_name, message).await
    }

    async fn handle_response(&mut self) -> Result<Event, ()> {
        self.handle_urc().await
    }

    async fn await_response(&mut self, timeout_s: u32) -> Result<(), Self::PollError> {
        if ERROR_OCCURRED.load(Ordering::Relaxed) {
            log::error!(target: "quectel","EC25 error occurred in uart Rx");
            // Reset state after 'reporting'
            ERROR_OCCURRED.store(false, Ordering::Relaxed);
            return Err(());
        }

        if self.urc.is_some() {
            return Ok(());
        }

        // Handle any URC received during init (e.g. qos=1,2 messages)
        if let Some(urc) = self.unexpected_urc_queue.dequeue() {
            self.urc = Some(urc);
            return Ok(());
        }

        // TODO the ERROR_OCCURRED flag is not polled here.
        // This means recovery from an error can potentially be very slow (bug#210?)
        // in case the application has set a long timeout (the longest timeout we set is 1 day!)
        match self
            .urc_subscription
            .next_message_pure()
            .with_timeout_ms(timeout_s * 1000)
            .await
        {
            Some(urc) => {
                self.urc = Some(urc);
                Ok(())
            }
            None => {
                // Timeout
                Err(())
            }
        }
    }

    /// Ask client to download a file from a specific url.
    /// Return Ok when download is done and temporarily stored for later retrieval.
    async fn download_file(&mut self, url: &str) -> Result<(), Error<Self::ClientError>> {
        // Delete file if it exists
        let _ = self.close_file().await;
        let _ = self.delete_file(TMP_FILE).await;
        let result = self.download_file(url).await;
        if result.is_err() {
            self.finish_download().await;
        }
        result
    }

    /// Read chunks of the downloaded file. Returns None if everything is read or when there is no data.
    async fn read_file_chunk(
        &mut self,
        chunk_size: usize,
    ) -> Result<Vec<u8, MAX_FILE_CHUNK_LEN>, FileError> {
        if chunk_size > MAX_FILE_CHUNK_LEN {
            return Err(FileError::ReadError);
        }
        match self.read_download_chunk(chunk_size).await {
            Ok(chunk) if !chunk.is_empty() => Ok(chunk),
            Ok(_) => {
                self.finish_download().await;
                Err(FileError::EndOfFile)
            }
            Err(err) => {
                log::error!(target: "quectel","Download read failed: {err:?}");
                self.finish_download().await;
                Err(FileError::ReadError)
            }
        }
    }

    async fn signal_quality(&mut self) -> Option<i16> {
        self.get_signal_quality().await.ok()
    }

    async fn cell_info(&mut self) -> Option<CellInfo> {
        match self.get_serving_cell().await {
            Ok(cell) => cell,
            Err(e) => {
                log::warn!(target: "quectel","Error getting serving cell: {e:?}");
                None
            }
        }
    }

    async fn sim_iccid(&mut self) -> Option<Iccid> {
        match self.client.send(&general::GetSimIccid).await {
            Ok(resp) => Some(resp.iccid),
            Err(e) => {
                log::warn!(target: "quectel","Error getting SIM ICCID: {e:?}");
                None
            }
        }
    }

    async fn modem_model(&mut self) -> VersionString {
        let cmd = general::GetModelId;
        let model_id = match self.client.send(&cmd).await.map_err(Error::Client) {
            Ok(v) => v.id,
            Err(e) => {
                log::error!(target: "quectel","Error getting modem model: {e:?}");
                return VersionString::new();
            }
        };

        into_version_string(model_id)
    }

    async fn modem_fw_version(&mut self) -> VersionString {
        let cmd = general::GetSoftwareVersion;
        let version = match self.client.send(&cmd).await.map_err(Error::Client) {
            Ok(v) => v.id,
            Err(e) => {
                log::error!(target: "quectel","Error getting modem fw version: {e:?}");
                return VersionString::new();
            }
        };

        into_version_string(version)
    }
}

fn into_version_string<const N: usize>(longer_string: heapless::String<N>) -> VersionString {
    let small_string: VersionString = match heapless::String::try_from(&longer_string[..]) {
        Ok(s) => s,
        Err(_) => {
            // Handle the error case appropriately
            let mut s = VersionString::new();
            s.push_str(&longer_string[..VERSION_STRING_MAX_LEN.min(longer_string.len())])
                .unwrap_or(());
            s
        }
    };
    small_string
}

#[cfg(test)]
mod test {
    use embedded_io_async::{ErrorKind, ErrorType};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    use super::*;

    struct Uart(UnboundedReceiver<&'static [u8]>);

    impl ErrorType for Uart {
        type Error = ErrorKind;
    }

    impl Read for Uart {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, ErrorKind> {
            let bytes = self.0.recv().await.ok_or(ErrorKind::Other)?;
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }
    }

    impl ErrorReport for Uart {
        fn error_occurred(&self) -> bool {
            false
        }
        fn reset_error(&mut self) {}
    }

    impl Suspendable for Uart {
        fn is_suspended(&self) -> bool {
            false
        }
        async fn await_resume(&self) {}
    }

    #[tokio::test(start_paused = true)]
    async fn partial_response_does_not_swallow_the_next() {
        let slot: &'static _ = Box::leak(Box::new(atat::ResponseSlot::new()));
        let urcs = Box::leak(Box::new(UrcChannel::new()));
        let buf = Box::leak(Box::new([0; INGRESS_BUF_SIZE]));
        let (module, uart) = unbounded_channel();
        let mut backend = QuectelBackend {
            ingress: Ingress::new(digester(), buf, slot, urcs),
            rx: Uart(uart),
        };

        let session = async {
            // A pause within a response is fine, as long as it is short
            module.send(b"\r\nCONNECT 4\r\nab").unwrap();
            delay_ms(PARTIAL_RESPONSE_MS / 2).await;
            module.send(b"cd\r\nOK\r\n").unwrap();
            let expected = atat::Response::ok(b"CONNECT 4\r\nabcd");
            assert_eq!(*slot.get().await.borrow(), expected);
            slot.reset();

            // Most of the 40 bytes got lost
            module.send(b"\r\nCONNECT 40\r\nab\r\nOK\r\n").unwrap();
            delay_ms(<general::AT as atat::AtatCmd>::MAX_TIMEOUT_MS).await;
            assert!(slot.try_get().is_none());

            module.send(b"\r\nOK\r\n").unwrap();
            assert_eq!(*slot.get().await.borrow(), atat::Response::ok(b""));
        };
        tokio::select! {
            _ = session => {}
            _ = backend.read_incoming() => unreachable!(),
        }
    }
}
