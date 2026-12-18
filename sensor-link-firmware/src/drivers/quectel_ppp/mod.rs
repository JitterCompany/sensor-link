//! PPP-based Quectel modem driver.
//!
//! Drop-in alternative to [`super::quectel`] behind the [`crate::mqtt::MqttClient`]
//! trait. The modem is used only as a bit-pipe: AT bring-up, then PPP data mode
//! (`ATD*99#`) with the full network stack on the MCU:
//! embassy-net (TCP/IP over PPP) → embedded-tls (mutual TLS, keys never leave
//! the MCU) → rust-mqtt (MQTT 5, QoS 1).
//!
//! This module is the only place where embedded-io-async 0.7 / heapless 0.9
//! types are used; conversions to the crate-wide 0.6 / 0.8 types happen at the
//! `MqttClient` boundary.

pub(crate) mod at_bringup;
pub mod mqtt_core;
pub mod ota;
pub mod pem;
mod session;
#[cfg(not(feature = "use-std"))]
mod time_driver;
pub mod tls;
pub mod uart_adapter;

use core::{cell::RefCell, net::Ipv4Addr, str::FromStr};

use embassy_net::{tcp::TcpSocket, ConfigV4, Ipv4Cidr, Stack, StackResources, StaticConfigV4};
use embassy_sync::{
    blocking_mutex::{raw::CriticalSectionRawMutex, Mutex as BlockingMutex},
    channel::Channel,
};
use embassy_time::Duration;
use embedded_io_async::{Read, Write};
use embedded_tls::{TlsConfig, TlsConnection, TlsContext};
use heapless::String;
use sensor_link_protocol::{info::VersionString, Error, MAX_FILE_CHUNK_LEN, MAX_TOPIC_LEN};
use static_cell::StaticCell;

use crate::{
    drivers::quectel::power::ModemPower,
    monotonic_time::FutureTimeout,
    mqtt::{Event, FileError, MqttClient, Will},
    traits::{BaudRateControl, ErrorReport, Split, Suspend, Suspendable},
    utils::select::{select2, select3, Select2, Select3},
};

use at_bringup::{AtEngine, BringupConfig, ModemInfo};
use mqtt_core::MqttCore;
use tls::{CipherSuite, DeviceCryptoProvider, TlsMaterial};
use uart_adapter::{PppIo, FILL_BUF_LEN};

pub use crate::drivers::quectel::{Config, Credentials};
/// The bound of the RNG the host passes to [`new`]
pub use embedded_tls::CryptoRngCore;

/// Frontend + backend, as returned by [`new`].
pub type DriverPair<W, R, V, U, RNG> = (QuectelPpp<RNG>, QuectelPppBackend<W, R, V, U>);

/// PDP context used in `AT+CGDCONT`; PPP negotiation activates it.
const PPP_CONTEXT_ID: u8 = 1;
/// Waiting for the PPP link + IPCP after requesting the link up.
const LINK_UP_TIMEOUT_MS: u32 = 180_000;
/// DNS / TCP connect / TLS handshake step budget.
const STEP_TIMEOUT_MS: u32 = 30_000;
/// A TCP connection that gets no answer for this long is aborted. Without it a
/// write on a dead link waits forever.
const TCP_TIMEOUT_S: u64 = 60;
/// Backoff between bring-up attempts while the link is wanted.
const BRINGUP_RETRY_MS: u32 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverError {
    /// PPP link did not come up in time.
    LinkTimeout,
    /// DNS resolution failed.
    Dns,
    /// TCP connect failed.
    Tcp,
    /// TLS handshake failed.
    Tls,
    /// MQTT-level failure.
    Mqtt,
    /// The broker refused the request, for example a publish to a topic its
    /// ACL denies. The connection itself is fine.
    Rejected,
}

impl From<mqtt_core::CoreError> for Error<DriverError> {
    fn from(error: mqtt_core::CoreError) -> Self {
        Error::Client(match error {
            mqtt_core::CoreError::Rejected => DriverError::Rejected,
            _ => DriverError::Mqtt,
        })
    }
}

#[derive(Debug)]
pub enum InitError {
    /// CA / client cert / client key rejected.
    Credentials(tls::MaterialError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkCommand {
    Up,
    Down,
}

type CmdChannel = Channel<CriticalSectionRawMutex, LinkCommand, 4>;
static CMD: CmdChannel = Channel::new();
static MODEM_INFO: BlockingMutex<CriticalSectionRawMutex, RefCell<ModemInfo>> =
    BlockingMutex::new(RefCell::new(ModemInfo {
        signal_quality: None,
        model: String::new(),
        fw_version: String::new(),
    }));

static PPP_STATE: StaticCell<embassy_net_ppp::State<2, 2>> = StaticCell::new();
static STACK_RESOURCES: StaticCell<StackResources<3>> = StaticCell::new();
static PPP_FILL_BUF: StaticCell<[u8; FILL_BUF_LEN]> = StaticCell::new();

/// Creates the driver pair: the frontend implements [`MqttClient`], the
/// backend owns the UART and runs the link (spawn [`QuectelPppBackend::run`]
/// as a task, like the AT driver's `read_incoming`).
///
/// Only a single instance per firmware image is supported (static buffers).
pub fn new<W, R, V, U, RNG>(
    uart: impl Split<W, R, U>,
    power: V,
    config: Config,
    credentials: Credentials,
    mut rng: RNG,
) -> Result<DriverPair<W, R, V, U, RNG>, InitError>
where
    W: Write,
    R: Read + ErrorReport + Suspendable,
    V: ModemPower,
    U: Suspend + BaudRateControl,
    RNG: CryptoRngCore,
{
    let material = TlsMaterial::from_pem(
        credentials.ca_cert.as_bytes(),
        credentials.client_cert,
        credentials.client_key,
    )
    .map_err(InitError::Credentials)?;

    let (device, ppp_runner) = embassy_net_ppp::new(PPP_STATE.init(embassy_net_ppp::State::new()));
    let seed = u64::from(rng.next_u32()) << 32 | u64::from(rng.next_u32());
    let (stack, net_runner) = embassy_net::new(
        device,
        embassy_net::Config::default(),
        STACK_RESOURCES.init(StackResources::new()),
        seed,
    );

    let (uart, tx, rx) = uart.split();

    Ok((
        QuectelPpp {
            stack,
            config,
            material,
            rng,
            session: None,
            ota: None,
        },
        QuectelPppBackend {
            tx,
            rx,
            uart,
            power,
            engine: AtEngine::take(),
            ppp_runner,
            net_runner,
            stack,
            fill_buf: PPP_FILL_BUF.init([0; FILL_BUF_LEN]),
        },
    ))
}

// ---------------------------------------------------------------------------
// Backend: owns the UART, drives AT bring-up and the PPP + network runners.
// ---------------------------------------------------------------------------

pub struct QuectelPppBackend<W, R, V, U> {
    tx: W,
    rx: R,
    uart: U,
    power: V,
    engine: AtEngine,
    ppp_runner: embassy_net_ppp::Runner<'static>,
    net_runner: embassy_net::Runner<'static, embassy_net_ppp::Device<'static>>,
    stack: Stack<'static>,
    fill_buf: &'static mut [u8; FILL_BUF_LEN],
}

impl<W, R, V, U> QuectelPppBackend<W, R, V, U>
where
    W: Write,
    R: Read + ErrorReport + Suspendable,
    V: ModemPower,
    U: Suspend + BaudRateControl,
{
    /// Drives the modem link; never returns. Spawn as its own task.
    pub async fn run(&mut self) -> ! {
        let Self {
            tx,
            rx,
            uart,
            power,
            engine,
            ppp_runner,
            net_runner,
            stack,
            fill_buf,
        } = self;

        let control = async {
            let mut desired = LinkCommand::Down;
            loop {
                // Latest queued command wins.
                while let Ok(cmd) = CMD.try_receive() {
                    desired = cmd;
                }
                if desired == LinkCommand::Down {
                    if power.is_powered() {
                        uart.suspend();
                        power.power_off();
                        log::info!(target: "quectel-ppp", "modem powered down");
                    }
                    desired = CMD.receive().await;
                    continue;
                }

                let bringup_cfg = BringupConfig {
                    context_id: PPP_CONTEXT_ID,
                };
                let info = match engine.bringup(tx, rx, uart, power, &bringup_cfg).await {
                    Ok(info) => info,
                    Err(e) => {
                        log::warn!(target: "quectel-ppp", "bring-up failed: {e:?}");
                        // The modem may still be in data mode. Retry from power-on.
                        uart.suspend();
                        power.power_off();
                        if let Some(cmd) = CMD.receive().with_timeout_ms(BRINGUP_RETRY_MS).await {
                            desired = cmd;
                        }
                        continue;
                    }
                };
                MODEM_INFO.lock(|slot| *slot.borrow_mut() = info);

                // PPP data mode until the link dies or a Down arrives.
                log::info!(target: "quectel-ppp", "entering PPP data mode");
                let ppp = {
                    let io = PppIo::new(&mut *rx, &mut *tx, &mut fill_buf[..]);
                    let ppp_config = embassy_net_ppp::Config {
                        username: b"",
                        password: b"",
                    };
                    let stack = *stack;
                    ppp_runner.run(io, ppp_config, move |status| {
                        stack.set_config_v4(ipv4_config(&status));
                    })
                };
                match select2(ppp, CMD.receive()).await {
                    Select2::A(result) => {
                        log::warn!(target: "quectel-ppp", "PPP ended: {result:?}");
                        stack.set_config_v4(ConfigV4::None);
                        // The modem may be in data mode, in command mode or dead.
                        // Power it off, so the next bring-up starts from power-on.
                        uart.suspend();
                        power.power_off();
                        if let Some(cmd) = CMD.receive().with_timeout_ms(BRINGUP_RETRY_MS).await {
                            desired = cmd;
                        }
                    }
                    Select2::B(cmd) => {
                        desired = cmd;
                        if desired == LinkCommand::Down {
                            stack.set_config_v4(ConfigV4::None);
                            engine.shutdown(tx, rx).await;
                            uart.suspend();
                            power.power_off();
                            log::info!(target: "quectel-ppp", "modem powered down");
                        }
                    }
                }
            }
        };

        #[cfg(not(feature = "use-std"))]
        let timers = time_driver::run();
        #[cfg(feature = "use-std")]
        let timers = core::future::pending::<core::convert::Infallible>();

        match select3(control, net_runner.run(), timers).await {
            Select3::A(never) => never,
            Select3::B(never) => never,
            Select3::C(never) => match never {},
        }
    }
}

fn ipv4_config(status: &embassy_net_ppp::Ipv4Status) -> ConfigV4 {
    let Some(address) = status.address else {
        return ConfigV4::None;
    };
    // embassy-net uses heapless 0.9 types.
    let mut dns_servers = heapless09::Vec::new();
    for server in status.dns_servers.iter().flatten() {
        let _ = dns_servers.push(*server);
    }
    ConfigV4::Static(StaticConfigV4 {
        // Point-to-point link: no subnet, no gateway.
        address: Ipv4Cidr::new(address, 32),
        gateway: None,
        dns_servers,
    })
}

// ---------------------------------------------------------------------------
// Frontend: MqttClient implementation over the stack handle.
// ---------------------------------------------------------------------------

/// Either a TLS session or a plain TCP socket (`config.use_tls`).
// The size difference is fine: exactly one Transport exists, in a static-
// sized session slot; no alloc to box the large variant with.
#[allow(clippy::large_enum_variant)]
enum Transport {
    Tls(TlsConnection<'static, TcpSocket<'static>, CipherSuite>),
    Plain(TcpSocket<'static>),
}

impl embedded_io_async_07::ErrorType for Transport {
    type Error = embedded_io_async_07::ErrorKind;
}

impl embedded_io_async_07::Read for Transport {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Self::Error> {
        use embedded_io_async_07::Error;
        match self {
            Transport::Tls(tls) => tls.read(buf).await.map_err(|e| e.kind()),
            Transport::Plain(socket) => socket.read(buf).await.map_err(|e| e.kind()),
        }
    }
}

impl embedded_io_async_07::Write for Transport {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Self::Error> {
        use embedded_io_async_07::Error;
        match self {
            Transport::Tls(tls) => tls.write(buf).await.map_err(|e| e.kind()),
            Transport::Plain(socket) => socket.write(buf).await.map_err(|e| e.kind()),
        }
    }

    async fn flush(&mut self) -> Result<(), Self::Error> {
        use embedded_io_async_07::Error;
        match self {
            Transport::Tls(tls) => tls.flush().await.map_err(|e| e.kind()),
            Transport::Plain(socket) => socket.flush().await.map_err(|e| e.kind()),
        }
    }
}

// Safety: embassy-net's Stack and rust-mqtt's receive buffer are !Send by
// design (single-executor RefCell/raw-pointer state). The driver pair must
// run at ONE RTIC priority level (the app runs `network` and the backend task
// both at priority 2): tasks on the same priority never preempt each other,
// which upholds the single-executor assumption RTIC's Send bound would
// otherwise enforce.
unsafe impl<RNG: Send> Send for QuectelPpp<RNG> {}
unsafe impl<W: Send, R: Send, V: Send, U: Send> Send for QuectelPppBackend<W, R, V, U> {}

pub struct QuectelPpp<RNG> {
    stack: Stack<'static>,
    config: Config,
    material: TlsMaterial,
    rng: RNG,
    session: Option<MqttCore<'static, Transport>>,
    ota: Option<ota::HttpBody<TcpSocket<'static>>>,
}

impl<RNG: CryptoRngCore> QuectelPpp<RNG> {
    /// Tears the session down and returns the buffers to the pool.
    fn drop_session(&mut self) {
        if self.session.take().is_some() {
            // Safety: the session (socket, TLS, MQTT core — every user of the
            // lease) was just dropped.
            unsafe { session::release() };
        }
    }

    /// Resolves a host name or IPv4 literal.
    async fn resolve(&self, host: &str) -> Result<embassy_net::IpAddress, Error<DriverError>> {
        match Ipv4Addr::from_str(host) {
            Ok(ip) => Ok(embassy_net::IpAddress::Ipv4(ip)),
            Err(_) => {
                let addresses = self
                    .stack
                    .dns_query(host, embassy_net::dns::DnsQueryType::A)
                    .with_timeout_ms(STEP_TIMEOUT_MS)
                    .await
                    .ok_or(Error::TimeOut)?
                    .map_err(|_| Error::Client(DriverError::Dns))?;
                addresses
                    .first()
                    .copied()
                    .ok_or(Error::Client(DriverError::Dns))
            }
        }
    }

    fn drop_ota(&mut self) {
        if self.ota.take().is_some() {
            // Safety: the OTA socket/body reader was just dropped.
            unsafe { session::release_ota() };
        }
    }

    /// Opens TCP (+ TLS) using the buffers of an already-taken lease.
    async fn open_transport(
        &mut self,
        lease: session::SessionLease,
    ) -> Result<Transport, Error<DriverError>> {
        let address = self.resolve(self.config.host).await?;

        let mut socket = TcpSocket::new(self.stack, lease.tcp_rx, lease.tcp_tx);
        socket.set_timeout(Some(Duration::from_secs(TCP_TIMEOUT_S)));
        // Every MQTT packet is flushed as a whole. Nagle would hold back the last
        // segment of a packet until the broker's delayed ACK.
        socket.set_nagle_enabled(false);
        socket
            .connect((address, self.config.port))
            .with_timeout_ms(STEP_TIMEOUT_MS)
            .await
            .ok_or(Error::TimeOut)?
            .map_err(|_| Error::Client(DriverError::Tcp))?;

        if !self.config.use_tls {
            return Ok(Transport::Plain(socket));
        }

        let mut tls = TlsConnection::new(socket, lease.tls_rx, lease.tls_tx);
        let tls_config = TlsConfig::new().with_server_name(self.config.host);
        let provider = DeviceCryptoProvider::new(&self.material, &mut self.rng);
        tls.open(TlsContext::new(&tls_config, provider))
            .with_timeout_ms(STEP_TIMEOUT_MS)
            .await
            .ok_or(Error::TimeOut)?
            .map_err(|e| {
                log::error!(target: "quectel-ppp", "TLS handshake failed: {e:?}");
                Error::Client(DriverError::Tls)
            })?;
        Ok(Transport::Tls(tls))
    }

    async fn connect_inner(
        &mut self,
        client_id: &str,
        will: Will,
        clean_session: bool,
    ) -> Result<(), Error<DriverError>> {
        self.drop_session();

        CMD.send(LinkCommand::Up).await;
        self.stack
            .wait_config_up()
            .with_timeout_ms(LINK_UP_TIMEOUT_MS)
            .await
            .ok_or(Error::Client(DriverError::LinkTimeout))?;

        let lease = session::take();
        let bump = unsafe { session::bump() };
        let transport = match self.open_transport(lease).await {
            Ok(t) => t,
            Err(e) => {
                // Everything built on the lease is gone at this point.
                unsafe { session::release() };
                return Err(e);
            }
        };

        let mut core = MqttCore::new(bump);
        match core
            .connect(transport, client_id, &will, !clean_session)
            .await
        {
            Ok(()) => {
                self.session = Some(core);
                Ok(())
            }
            Err(e) => {
                drop(core);
                unsafe { session::release() };
                log::error!(target: "quectel-ppp", "MQTT connect failed: {e:?}");
                Err(Error::Client(DriverError::Mqtt))
            }
        }
    }

    /// Publish without waiting for the PUBACK, with at most `window` publishes
    /// (1 to 8) unanswered. An `Err` can belong to an earlier publish.
    pub async fn publish_windowed(
        &mut self,
        topic: &str,
        message: &[u8],
        window: usize,
    ) -> Result<(), Error<DriverError>> {
        self.core()?
            .publish_windowed(topic, message, window)
            .await
            .map_err(Error::from)
    }

    /// Wait until every [`Self::publish_windowed`] publish is answered.
    pub async fn wait_for_publishes(&mut self) -> Result<(), Error<DriverError>> {
        self.core()?.wait_for_publishes().await.map_err(Error::from)
    }

    fn core(&mut self) -> Result<&mut MqttCore<'static, Transport>, Error<DriverError>> {
        self.session.as_mut().ok_or(Error::MQTT("not connected"))
    }
}

impl<RNG: CryptoRngCore> MqttClient for QuectelPpp<RNG> {
    type ClientError = DriverError;
    type PollError = ();

    async fn connect(&mut self, client_id: &str, will: Will) -> Result<(), Error<DriverError>> {
        self.connect_inner(client_id, will, true).await
    }

    async fn reconnect(&mut self) -> Result<(), Error<DriverError>> {
        // Dead code in practice: the network task always runs full connects.
        Err(Error::MQTT("reconnect unsupported; use connect"))
    }

    async fn disconnect(&mut self) -> Result<(), Error<DriverError>> {
        if let Some(mut core) = self.session.take() {
            core.disconnect().await;
            drop(core);
            unsafe { session::release() };
        }
        CMD.send(LinkCommand::Down).await;
        Ok(())
    }

    async fn subscribe(&mut self, topic: String<MAX_TOPIC_LEN>) -> Result<(), Error<DriverError>> {
        self.core()?
            .subscribe(topic.as_str())
            .await
            .map_err(Error::from)
    }

    async fn unsubscribe(
        &mut self,
        topic: String<MAX_TOPIC_LEN>,
    ) -> Result<(), Error<DriverError>> {
        self.core()?
            .unsubscribe(topic.as_str())
            .await
            .map_err(Error::from)
    }

    async fn publish(
        &mut self,
        topic: String<MAX_TOPIC_LEN>,
        message: &[u8],
    ) -> Result<(), Error<DriverError>> {
        self.core()?
            .publish(topic.as_str(), message)
            .await
            .map_err(Error::from)
    }

    async fn await_response(&mut self, timeout_s: u32) -> Result<(), Self::PollError> {
        match self.session.as_mut() {
            Some(core) => core.await_event(timeout_s).await.map(|_| ()),
            None => Err(()),
        }
    }

    async fn handle_response(&mut self) -> Result<Event, ()> {
        let core = self.session.as_mut().ok_or(())?;
        if let Some(message) = core.take_message() {
            return Ok(Event::ReceivedMessage(message));
        }
        if core.take_lost() {
            return Ok(Event::Disconnected);
        }
        Err(())
    }

    async fn download_file(&mut self, url: &str) -> Result<(), Error<DriverError>> {
        self.drop_ota();

        let parsed = ota::parse_url(url).map_err(|e| {
            log::error!(target: "quectel-ppp", "OTA url rejected: {e:?}");
            Error::MQTT("unsupported OTA url")
        })?;
        let address = self.resolve(parsed.host).await?;

        let lease = session::take_ota();
        let mut socket = TcpSocket::new(self.stack, lease.rx, lease.tx);
        socket.set_timeout(Some(Duration::from_secs(TCP_TIMEOUT_S)));
        let connected = socket
            .connect((address, parsed.port))
            .with_timeout_ms(STEP_TIMEOUT_MS)
            .await;
        let opened = match connected {
            Some(Ok(())) => {
                ota::HttpBody::open(socket, parsed.host, parsed.path)
                    .with_timeout_ms(STEP_TIMEOUT_MS)
                    .await
            }
            _ => None,
        };
        match opened {
            Some(Ok(body)) => {
                self.ota = Some(body);
                Ok(())
            }
            other => {
                let reason = match other {
                    None => "timeout",
                    Some(Err(_)) => "http error",
                    Some(Ok(_)) => unreachable!(),
                };
                log::error!(target: "quectel-ppp", "OTA download failed to start: {reason}");
                unsafe { session::release_ota() };
                Err(Error::MQTT("OTA download failed"))
            }
        }
    }

    async fn read_file_chunk(
        &mut self,
        chunk_size: usize,
    ) -> Result<heapless::Vec<u8, MAX_FILE_CHUNK_LEN>, FileError> {
        // Long downloads must not starve the MQTT keepalive.
        if let Some(core) = self.session.as_mut() {
            let _ = core.maybe_ping().await;
        }

        let Some(body) = self.ota.as_mut() else {
            return Err(FileError::FileNotFound);
        };
        let mut chunk = heapless::Vec::new();
        let len = chunk_size.min(MAX_FILE_CHUNK_LEN);
        chunk.resize(len, 0).map_err(|_| FileError::ReadError)?;

        match body.read(&mut chunk[..]).await {
            Ok(0) => {
                self.drop_ota();
                Err(FileError::EndOfFile)
            }
            Ok(n) => {
                chunk.truncate(n);
                Ok(chunk)
            }
            Err(e) => {
                log::error!(target: "quectel-ppp", "OTA read failed: {e:?}");
                self.drop_ota();
                Err(FileError::ReadError)
            }
        }
    }

    async fn signal_quality(&mut self) -> Option<i16> {
        MODEM_INFO.lock(|slot| slot.borrow().signal_quality)
    }

    async fn modem_model(&mut self) -> VersionString {
        MODEM_INFO.lock(|slot| slot.borrow().model.clone())
    }

    async fn modem_fw_version(&mut self) -> VersionString {
        MODEM_INFO.lock(|slot| slot.borrow().fw_version.clone())
    }
}
