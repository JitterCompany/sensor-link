//! Bench firmware: the highest HTTP and MQTT throughput of an LTE modem on a UART.
#![no_std]
#![no_main]

mod board;
mod config;
mod load;
mod modem;
mod own_stack;
mod ppp;
mod suite;

use core::fmt::Write as _;

use board::{Irqs, ModemUart, SlotPins};
use embassy_executor::raw::Executor;
use embassy_futures::select::{Either4, select4};
use embassy_net::{ConfigV4, Ipv4Cidr, StackResources, StaticConfigV4};
use embassy_net_ppp::Ipv4Status;
use embassy_stm32::{Peripherals, rng::Rng};
use embassy_sync::zerocopy_channel::Channel;
use embassy_time::{Duration, with_timeout};
use log::{error, info, warn};
use modem::{Modem, ModemError};
use ppp::{Frame, PppPort};
use static_cell::{ConstStaticCell, StaticCell};

/// Packets that wait between TCP and PPP
const PACKETS: usize = 8;
/// PPP frames that wait for the UART
const FRAMES: usize = 4;
const LINK_TIMEOUT: Duration = Duration::from_secs(60);

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    critical_section::with(|_| {
        // SAFETY: interrupts are off and the core stops below, so nothing else uses
        // the channel any more.
        if let Some(mut channel) = unsafe { rtt_target::UpChannel::conjure(0) } {
            channel.set_mode(rtt_target::ChannelMode::NoBlockTrim);
            let _ = writeln!(channel, "PANIC: {info}");
        }
    });
    loop {
        cortex_m::asm::wfi();
    }
}

#[cortex_m_rt::entry]
fn start() -> ! {
    let channels = rtt_target::rtt_init! {
        up: {
            0: {
                size: 16384,
                mode: rtt_target::ChannelMode::NoBlockTrim,
                name: "Terminal"
            }
        }
        section_cb: ".rtt_cb"
    };
    rtt_target::set_print_channel(channels.up.0);
    rtt_target::init_logger_with_level(log::LevelFilter::Info);

    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    let peripherals = embassy_stm32::init(board::config());
    let executor = EXECUTOR.init(Executor::new(core::ptr::null_mut()));
    executor
        .spawner()
        .spawn(main(peripherals).expect("spawned once"));
    load::run(executor)
}

#[embassy_executor::task]
async fn main(p: Peripherals) {
    info!("modem-throughput {}", env!("CARGO_PKG_VERSION"));
    let mut power = board::slot_power(p.PG6, p.PB12);
    power.power_on().await;
    let uart = ModemUart::new(
        SlotPins {
            usart: p.USART3,
            from_modem: p.PB10,
            to_modem: p.PB11,
            rts: p.PB14,
            cts: p.PB13,
            tx_dma: p.DMA1_CH2,
            rx_dma: p.DMA1_CH1,
        },
        115_200,
    );
    let mut modem = Modem::new(uart);

    if let Err(error) = bench(&mut modem, Rng::new(p.RNG, Irqs)).await {
        error!("stopped: {error:?}");
    }
    modem.shut_down().await;
    power.power_off();
    info!("DONE");
}

async fn bench(
    modem: &mut Modem,
    mut rng: Rng<'static, embassy_stm32::peripherals::RNG>,
) -> Result<(), ModemError> {
    let baudrate = modem.start().await?;
    modem.attach().await?;
    modem.log_facts().await;
    modem.log_signal().await;

    static PPP_STATE: ConstStaticCell<embassy_net_ppp::State<PACKETS, PACKETS>> =
        ConstStaticCell::new(embassy_net_ppp::State::new());
    static RESOURCES: ConstStaticCell<StackResources<3>> =
        ConstStaticCell::new(StackResources::new());
    static QUEUE: ConstStaticCell<[Frame; FRAMES]> =
        ConstStaticCell::new([const { Frame::EMPTY }; FRAMES]);

    let session = rand_core::RngCore::next_u32(&mut rng);
    let (device, mut ppp_runner) = embassy_net_ppp::new(PPP_STATE.take());
    let (stack, mut net_runner) = embassy_net::new(
        device,
        embassy_net::Config::default(),
        RESOURCES.take(),
        rand_core::RngCore::next_u64(&mut rng),
    );
    let mut queue = Channel::new(QUEUE.take());
    let (frames_in, frames_out) = queue.split();

    let ModemUart { tx, rx } = modem.enter_data_mode().await?;
    let no_login = embassy_net_ppp::Config {
        username: b"",
        password: b"",
    };
    let link = ppp_runner.run(PppPort::new(rx, frames_in), no_login, |status| {
        info!("PPP up: {status:?}");
        stack.set_config_v4(address_config(&status));
    });
    let suite = async {
        if with_timeout(LINK_TIMEOUT, stack.wait_config_up())
            .await
            .is_err()
        {
            warn!("no address from PPP");
            return;
        }
        match config::SERVER {
            Some(server) => suite::run_all(stack, server, baudrate, session, rng).await,
            None => info!("no MODEM_SERVER, so no runs"),
        }
    };
    match select4(suite, link, net_runner.run(), ppp::transmit(tx, frames_out)).await {
        Either4::First(()) => {}
        Either4::Second(result) => warn!("PPP ended: {result:?}"),
        Either4::Third(never) => never,
        Either4::Fourth(error) => warn!("UART write failed: {error:?}"),
    }

    modem.leave_data_mode().await?;
    modem.log_signal().await;
    if let Some(server) = config::SERVER {
        own_stack::run_all(modem, server, baudrate, session).await?;
        modem.log_signal().await;
    }
    Ok(())
}

/// A point-to-point link has no subnet and no gateway.
fn address_config(status: &Ipv4Status) -> ConfigV4 {
    let Some(address) = status.address else {
        return ConfigV4::None;
    };
    ConfigV4::Static(StaticConfigV4 {
        address: Ipv4Cidr::new(address, 32),
        gateway: None,
        dns_servers: status.dns_servers.iter().flatten().copied().collect(),
    })
}
