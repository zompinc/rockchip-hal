//! Milestone 6: boots the AIC8800D80's firmware (as `dram-aic-boot`) and
//! starts an open access point, `rockchip-hal` on channel 11, the way Linux's
//! `aic8800_fdrv` starts one for hostapd. Then it listens for two minutes,
//! counting the frames that come in (probe requests, authentications,
//! association requests) without answering them: a phone sees the network
//! but cannot join it yet. Ends with `wifi-ap: ...`.
//!
//! Needs the firmware files: `sh scripts/fetch-aic-firmware.sh`, then
//! `cargo run --release --features aic-firmware --bin dram-wifi-ap`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800, Packet,
        boot::{self, Firmware},
        wifi,
    },
    gpio::Pin,
    grf, mmu,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

/// The network's name.
const SSID: &[u8] = b"rockchip-hal";
/// Channel 11, 2462 MHz: the quietest of 1, 6 and 11 at the bench.
const CHANNEL: u8 = 11;
/// How long to listen once the access point is up.
const LISTEN_US: u64 = 120_000_000;

macro_rules! fw {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../aic-fw/", $name))
    };
}

const FIRMWARE: Firmware<'static> = Firmware {
    table: fw!("fw_patch_table_8800d80_u02.bin"),
    adid: fw!("fw_adid_8800d80_u02.bin"),
    patch: fw!("fw_patch_8800d80_u02.bin"),
    ext: &[fw!("fw_patch_8800d80_u02_ext0.bin")],
    wifi: fw!("fmacfw_8800d80_u02.bin"),
};

fn main() -> ! {
    timer::init();
    // Caches on: DRAM works, since the blob set it up before this ran.
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} wifi-ap", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);
    grf::on_board_antenna();

    let mut host = Host::sdmmc1();
    if let Err(e) = run(&mut host, &mut uart) {
        writeln!(uart, "wifi-ap: failed: {e:?}").ok();
    }
    loop {
        core::hint::spin_loop();
    }
}

fn run(host: &mut Host, uart: &mut Uart2) -> Result<(), boot::BootError> {
    let chip = |name| move |e| boot::BootError::Chip(name, e);
    host.init()
        .map_err(|e| boot::BootError::Chip("host init", aic8800::Error::Sdio(e.into())))?;
    let card = Card::init(host).map_err(|e| chip("card init")(e.into()))?;
    // Room for the largest read the chip offers, 0x70 blocks.
    #[expect(
        clippy::large_stack_arrays,
        reason = "programs in DRAM have a 1 MiB stack (link-dram.x)"
    )]
    let mut rx = [0; 0x70 * 512];
    let mut aic = Aic8800::new(card, &mut rx).map_err(chip("function 1 setup"))?;

    let start = timer::now_us();
    let status = boot::boot(&mut aic, &FIRMWARE, |_, _| {})?;
    writeln!(
        uart,
        "firmware started in {} ms; status {status:#010x}",
        (timer::now_us() - start) / 1000
    )
    .ok();

    // Wake it as Linux's Wi-Fi driver does on taking over.
    aic.card()
        .write_byte(1, 0x02, 0x11)
        .map_err(|e| chip("wake")(e.into()))?;
    timer::delay_us(5_000);

    let (vif, mac) = wifi::start_interface(&mut aic, wifi::Role::AccessPoint, |_| {})
        .map_err(|(step, e)| boot::BootError::Chip(step, e))?;
    writeln!(uart, "AP interface {vif}, MAC {mac:02x?}").ok();
    aic.request(
        wifi::id::MM_SET_COEX_REQ,
        wifi::task::MM,
        &wifi::coex(),
        wifi::cfm(wifi::id::MM_SET_COEX_REQ),
    )
    .map_err(chip("coexistence"))?;
    aic.request(
        wifi::id::MM_SET_FILTER_REQ,
        wifi::task::MM,
        &wifi::ap_filter(),
        wifi::cfm(wifi::id::MM_SET_FILTER_REQ),
    )
    .map_err(chip("filter"))?;

    let beacon = wifi::open_beacon(SSID, CHANNEL, mac);
    aic.request(
        wifi::id::APM_SET_BEACON_IE_REQ,
        wifi::task::APM,
        &wifi::set_beacon(vif, &beacon),
        wifi::cfm(wifi::id::APM_SET_BEACON_IE_REQ),
    )
    .map_err(chip("beacon"))?;
    let cfm = aic
        .request(
            wifi::id::APM_START_REQ,
            wifi::task::APM,
            &wifi::apm_start(vif, CHANNEL, &beacon),
            wifi::cfm(wifi::id::APM_START_REQ),
        )
        .map_err(chip("AP start"))?;
    let b = |i: usize| cfm.get(i).copied().unwrap_or(0xFF);
    writeln!(
        uart,
        "AP start: status {}, interface {}, channel context {}, broadcast station {}",
        b(0),
        b(1),
        b(2),
        b(3)
    )
    .ok();
    if b(0) != 0 {
        writeln!(uart, "wifi-ap: failed: AP start status {}", b(0)).ok();
        return Ok(());
    }
    writeln!(
        uart,
        "wifi-ap: up as {} on channel {CHANNEL}, {} ms after start",
        core::str::from_utf8(SSID).unwrap_or("?"),
        (timer::now_us() - start) / 1000
    )
    .ok();

    let mut seen = Seen::default();
    let listen = timer::now_us();
    let mut report = listen;
    while timer::now_us() - listen < LISTEN_US {
        // A quiet second is no error: the firmware beacons by itself.
        match aic.poll(1_000_000, |packet| seen.take(uart, packet)) {
            Ok(()) | Err(aic8800::Error::Timeout) => {}
            Err(e) => return Err(chip("listen")(e)),
        }
        if timer::now_us() - report >= 10_000_000 {
            report = timer::now_us();
            seen.report(uart, (report - listen) / 1_000_000);
        }
    }
    seen.report(uart, LISTEN_US / 1_000_000);
    writeln!(uart, "wifi-ap: done").ok();
    Ok(())
}

/// Frames and messages that came in while listening.
#[derive(Default)]
struct Seen {
    probes: u32,
    auths: u32,
    assocs: u32,
    other_frames: u32,
    messages: u32,
}

impl Seen {
    fn take(&mut self, uart: &mut Uart2, packet: Packet<'_>) {
        match packet {
            Packet::Data(_, frame) => {
                let fc = frame.first().copied().unwrap_or(0);
                let from = frame.get(10..16).unwrap_or(&[]);
                let (count, name) = match fc {
                    0x40 => (&mut self.probes, "probe request"),
                    0xB0 => (&mut self.auths, "authentication"),
                    0x00 => (&mut self.assocs, "association request"),
                    _ => (&mut self.other_frames, "frame"),
                };
                *count += 1;
                if *count <= 3 {
                    writeln!(
                        uart,
                        "  {name} (fc {fc:02x}) from {from:02x?}, {} bytes",
                        frame.len()
                    )
                    .ok();
                }
            }
            Packet::Message(id, params) => {
                self.messages += 1;
                if self.messages <= 10 {
                    writeln!(uart, "  message {id:#06x}, {} bytes", params.len()).ok();
                }
            }
            Packet::Other(kind, bytes) => {
                writeln!(uart, "  packet type {kind:#04x}, {} bytes", bytes.len()).ok();
            }
        }
    }

    fn report(&self, uart: &mut Uart2, secs: u64) {
        writeln!(
            uart,
            "{secs:4} s: {} probe requests, {} authentications, {} association requests, {} other frames, {} messages",
            self.probes, self.auths, self.assocs, self.other_frames, self.messages
        )
        .ok();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        core::hint::spin_loop();
    }
}
