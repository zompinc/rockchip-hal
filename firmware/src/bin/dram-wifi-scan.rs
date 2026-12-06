//! Milestone 5: boots the AIC8800D80's firmware (as `dram-aic-boot`), sets
//! it up as a 2.4 GHz station the way Linux's `aic8800_fdrv` does, scans
//! channels 1-13 and prints each network found. Ends with `wifi-scan: ...`.
//!
//! Needs the firmware files: `sh scripts/fetch-aic-firmware.sh`, then
//! `cargo run --release --features aic-firmware --bin dram-wifi-scan`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800,
        boot::{self, Firmware},
        wifi,
    },
    gpio::Pin,
    grf,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// How long a scan may take: 13 channels, active, well under this.
const SCAN_TIMEOUT_US: u64 = 10_000_000;

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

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
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} aic-boot", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    if let Err(e) = run(&mut host, &mut uart) {
        writeln!(uart, "wifi-scan: failed: {e:?}").ok();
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
    let word = aic
        .mem_read(aic8800::CHIP_REV_ADDR)
        .map_err(chip("revision read"))?;
    let (rev, h) = aic8800::revision(word);
    writeln!(uart, "revision {rev}{}", if h { ", H chip" } else { "" }).ok();
    if h || !matches!(rev, 3 | 7) {
        writeln!(uart, "wifi-scan: these files are for U02/U03 chips, not H").ok();
        return Ok(());
    }

    let start = timer::now_us();
    let status = boot::boot(&mut aic, &FIRMWARE, |what, n| {
        writeln!(
            uart,
            "  {:6} ms {what}: {n:#x}",
            (timer::now_us() - start) / 1000
        )
        .ok();
    })?;
    writeln!(uart, "started; status {status:#010x}").ok();

    // Wake it as Linux's Wi-Fi driver does on taking over.
    aic.card()
        .write_byte(1, 0x02, 0x11)
        .map_err(|e| chip("wake")(e.into()))?;
    timer::delay_us(5_000);

    let (vif, mac) = wifi::start_station(&mut aic, |step| {
        writeln!(uart, "  {:6} ms {step}", (timer::now_us() - start) / 1000).ok();
    })
    .map_err(|(step, e)| boot::BootError::Chip(step, e))?;
    writeln!(uart, "station interface {vif}, MAC {mac:02x?}").ok();

    aic.send(
        wifi::id::SCANU_START_REQ,
        wifi::task::SCANU,
        &wifi::scan_start(vif),
    )
    .map_err(chip("scan start"))?;
    let scan_start = timer::now_us();
    let mut found = 0;
    let mut done = None;
    while done.is_none() && timer::now_us() - scan_start < SCAN_TIMEOUT_US {
        let r = aic.poll(SCAN_TIMEOUT_US, |id, params| match id {
            wifi::id::SCANU_START_CFM_ADDTIONAL => {
                writeln!(uart, "scan accepted").ok();
            }
            wifi::id::SCANU_RESULT_IND => {
                found += 1;
                match wifi::scan_result(params) {
                    Some(r) => writeln!(
                        uart,
                        "  ch {:2} {:4} dBm {:02x?} {}",
                        r.channel(),
                        r.rssi,
                        r.bssid,
                        core::str::from_utf8(r.ssid).unwrap_or("(not UTF-8)")
                    ),
                    None => writeln!(uart, "  unparsed result, {} bytes", params.len()),
                }
                .ok();
            }
            wifi::id::SCANU_START_CFM => done = Some(params.get(1).copied().unwrap_or(0xFF)),
            other => {
                writeln!(uart, "  message {other:#06x}, {} bytes", params.len()).ok();
            }
        });
        if let Err(e) = r {
            return Err(chip("scan")(e));
        }
    }
    match done {
        Some(status) => writeln!(
            uart,
            "wifi-scan: {found} result(s) in {} ms, status {status}",
            (timer::now_us() - scan_start) / 1000
        ),
        None => writeln!(uart, "wifi-scan: no end of scan; {found} result(s)"),
    }
    .ok();
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        core::hint::spin_loop();
    }
}
