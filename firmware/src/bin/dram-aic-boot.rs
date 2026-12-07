//! Milestone 4: downloads the AIC8800D80's Bluetooth patches and Wi-Fi
//! firmware through its boot ROM and starts the firmware, as Linux's
//! `aic8800_bsp` does, then checks it runs: it must answer a version request
//! that only the firmware, not the boot ROM, serves. Runs from DRAM, as the
//! firmware alone is over 300 KiB. Ends with `aic-boot: ...`.
//!
//! Needs the firmware files: `sh scripts/fetch-aic-firmware.sh`, then
//! `cargo run --release --features aic-firmware --bin dram-aic-boot`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800,
        boot::{self, Firmware},
        msg,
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
    writeln!(uart, "\nrockchip-hal {} aic-boot", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    if let Err(e) = run(&mut host, &mut uart) {
        writeln!(uart, "aic-boot: failed: {e:?}").ok();
    }
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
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
        writeln!(uart, "aic-boot: these files are for U02/U03 chips, not H").ok();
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

    // Wake it as Linux's Wi-Fi driver does on taking over, and see whether
    // it says it is awake (bit 4).
    let card = aic.card();
    card.write_byte(1, 0x02, 0x11)
        .map_err(|e| chip("wake")(e.into()))?;
    timer::delay_us(5_000);
    let awake = card
        .read_byte(1, aic8800::reg::INTR_PENDING)
        .map_err(|e| chip("wake")(e.into()))?;
    writeln!(uart, "function 1 register 1 after wake: {awake:#04x}").ok();

    let reply = aic
        .request(msg::MM_VERSION_REQ, msg::TASK_MM, &[], msg::MM_VERSION_CFM)
        .map_err(chip("version request"))?;
    let lmac = aic8800::word(reply, 0).unwrap_or(0);
    writeln!(uart, "aic-boot: firmware runs, LMAC version {lmac:#010x}").ok();
    Ok(())
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}
