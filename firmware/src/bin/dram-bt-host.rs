//! bt-classic on the Radxa ZERO 3W: boots the AIC8800D80 module, then runs
//! the bt-classic host stack over H4 on UART1. Discoverable and connectable
//! as `rockchip-hal`, it pairs (Just Works), serves wireless Android Auto's
//! RFCOMM record (channel 8) and echoes what arrives on it, as rpi-hal's and
//! sunxi-hal's hosts do. Link keys live in RAM, so a reset forgets bonds.
//! Prints `bt-host: ready at ...` once the controller is up. Between HCI
//! packets the core sleeps until UART1's receive interrupt; the poll counts
//! in the log show how often it woke.
//!
//! `cargo run --release --features aic-firmware,bluetooth --bin dram-bt-host`
//! (fetch the firmware first: `sh scripts/fetch-aic-firmware.sh`).

#![no_std]
#![no_main]

use bt_classic::gap::{self, ClassOfDevice, ControllerInfo, audio_video, major, service};
use bt_classic::host::{self, Handler, Requests, RfcommTx, Stack};
use bt_classic::l2cap::ChannelEvent;
use bt_classic::rfcomm::Dlc;
use bt_classic::rfcomm_service_record;
use bt_classic::sdp::{DataElement, ServiceRecord};
use bt_classic::security::{MemoryKeyStore, Notice, SecurityConfig};
use bt_classic::trace::{Direction, Sink, Traced};
use bt_classic::transport::SplitAcl;
use bt_hci::controller::ExternalController;
use bt_hci_serial::SerialTransport;
use core::fmt::Write;
use embassy_sync::blocking_mutex::raw::NoopRawMutex;
use rockchip_hal::{
    exec, gic, mmu, timer,
    uart::{self, CONSOLE_BAUD, Uart1, Uart2},
};

#[path = "common/aic.rs"]
mod aic;

rockchip_hal::entry!(main);

/// Wireless Android Auto's RFCOMM service.
const ANDROID_AUTO: u128 = 0x4de1_7a00_52cb_11e6_bdf4_0800_200c_9a66;
/// The channel Android Auto's record names.
const AA_CHANNEL: u8 = 8;

static AA_WIRELESS: ServiceRecord<'static> = rfcomm_service_record!(
    handle: 0x0001_0001,
    classes: [DataElement::Uuid128(ANDROID_AUTO)],
    channel: AA_CHANNEL,
    name: "AA Wireless",
);

static RECORDS: [ServiceRecord<'static>; 1] = [AA_WIRELESS];

fn main() -> ! {
    timer::init();
    // Caches on: DRAM works, since the blob set it up before this ran.
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} bt-host", env!("FIRMWARE_VERSION")).ok();

    if let Err(e) = aic::bring_up(&mut uart) {
        writeln!(uart, "bt-host: failed: boot {e:?}").ok();
        halt();
    }

    if let Err(gic::Stuck(step)) = gic::init() {
        writeln!(uart, "bt-host: failed: GIC stuck at {step}").ok();
        halt();
    }
    gic::set_handler(on_interrupt);
    let (mut rx, tx) = Uart1::new(aic::HCI_BAUD).split();
    rx.use_interrupt();
    gic::unmask();
    let transport: SerialTransport<NoopRawMutex, _, _> = SerialTransport::new(
        Traced::<_, _, 32>::new(rx, Direction::ControllerToHost, &HciLog),
        Traced::<_, _, 32>::new(tx, Direction::HostToController, &HciLog),
    );
    // A BR/EDR ACL packet is up to 1021 bytes plus headers.
    let split: SplitAcl<_, 1028> = SplitAcl::new(transport);
    let hci: ExternalController<_, 4> = ExternalController::new(split);

    let config = gap::Config {
        name: "rockchip-hal",
        class_of_device: ClassOfDevice::new(
            service::AUDIO,
            major::AUDIO_VIDEO,
            audio_video::WEARABLE_HEADSET,
        ),
        uuid16: &[],
        uuid128: &[ANDROID_AUTO],
        discoverable: true,
        connectable: true,
        secure_connections: true,
    };
    let mut stack = Stack::new(
        SecurityConfig::default(),
        &RECORDS,
        MemoryKeyStore::<4>::new(),
    );
    stack.rfcomm.register(AA_CHANNEL);

    let mut handler = Echo(Uart2::steal());
    let requests = Requests::new();
    // A UART1 read that finds nothing arms the receive interrupt, and
    // block_on sleeps until it fires.
    let error = exec::block_on(host::run(
        &hci,
        &mut stack,
        &config,
        &mut handler,
        &requests,
    ));
    writeln!(uart, "bt-host: failed: controller stopped: {error:?}").ok();
    halt();
}

fn on_interrupt(intid: u32) {
    if intid == gic::UART1 {
        uart::uart1_interrupt();
    }
}

fn halt() -> ! {
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

/// Logs each HCI packet's first bytes: `>` to the controller, `<` from it.
/// The console runs at 115,200 baud and blocks, so this slows the host down;
/// RTS flow control holds the controller off meanwhile.
struct HciLog;

impl Sink for HciLog {
    fn packet(&self, direction: Direction, packet: &[u8], original_len: usize) {
        let arrow = match direction {
            Direction::HostToController => '>',
            Direction::ControllerToHost => '<',
        };
        let shown = &packet[..packet.len().min(16)];
        writeln!(Uart2::steal(), "{arrow} {original_len:4} {shown:02x?}").ok();
    }
}

/// Logs progress and echoes RFCOMM data.
struct Echo(Uart2);

impl Handler for Echo {
    fn ready(&mut self, info: &ControllerInfo) {
        let a = info.bd_addr.raw();
        writeln!(
            self.0,
            "bt-host: ready at {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ACL buffers {} x {} bytes, {} polls",
            a[5],
            a[4],
            a[3],
            a[2],
            a[1],
            a[0],
            info.total_num_acl_data_packets,
            info.acl_data_packet_length,
            exec::polls()
        )
        .ok();
    }

    fn channel(&mut self, event: ChannelEvent) {
        writeln!(self.0, "L2CAP {event:?}").ok();
    }

    fn events_dropped(&mut self, count: u32) {
        writeln!(self.0, "{count} event(s) dropped").ok();
    }

    fn notice(&mut self, notice: Notice) {
        writeln!(self.0, "{notice:?} ({} polls)", exec::polls()).ok();
    }

    fn rfcomm_opened(&mut self, dlc: Dlc, _tx: &mut RfcommTx<'_>) {
        writeln!(self.0, "RFCOMM channel {} opened", dlc.channel()).ok();
    }

    fn rfcomm_data(&mut self, dlc: Dlc, data: &[u8], tx: &mut RfcommTx<'_>) {
        writeln!(
            self.0,
            "RFCOMM channel {}: {} byte(s)",
            dlc.channel(),
            data.len()
        )
        .ok();
        if let Err(e) = tx.send(dlc, data) {
            writeln!(self.0, "echo dropped: {e:?}").ok();
        }
    }

    fn rfcomm_closed(&mut self, dlc: Dlc) {
        writeln!(self.0, "RFCOMM channel {} closed", dlc.channel()).ok();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    halt();
}
