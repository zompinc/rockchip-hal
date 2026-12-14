//! `usb-regs` from DRAM, so it can boot from an SD card: the USB OTG
//! port's registers as the boot ROM leaves them after an SD boot, which
//! never starts its USB, to compare with MaskROM mode's. Also the clock
//! gates and resets (CRU) and the USB2 PHY's own registers. Only reads.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// The OTG port's DWC3 controller.
const DWC3: usize = 0xfcc0_0000;
/// The USB2 PHYs' GRF; the OTG port's registers are its first 0x100 bytes.
const USB2PHY_GRF: usize = 0xfdca_0000;
/// The pipe GRF, which also holds the USB 3 controllers' configuration.
const PIPE_GRF: usize = 0xfdc5_0000;
/// The CRU: clock gates from 0x300, resets from 0x400.
const CRU: usize = 0xfdd2_0000;
/// The PMU CRU, for the PHY's reference clock.
const PMUCRU: usize = 0xfdd0_0000;
/// USB2 PHY 0's own registers (Linux's `usb2phy0`).
const USB2PHY: usize = 0xfe8a_0000;

/// DWC3 registers by name, as Linux's `regdump` prints them.
const NAMED: [(&str, usize); 18] = [
    ("GSBUSCFG0", 0xc100),
    ("GSBUSCFG1", 0xc104),
    ("GCTL", 0xc110),
    ("GSTS", 0xc118),
    ("GUCTL1", 0xc11c),
    ("GSNPSID", 0xc120),
    ("GUID", 0xc128),
    ("GUCTL", 0xc12c),
    ("GUSB2PHYCFG(0)", 0xc200),
    ("GUSB3PIPECTL(0)", 0xc2c0),
    ("GEVNTADRLO(0)", 0xc400),
    ("GEVNTADRHI(0)", 0xc404),
    ("GEVNTSIZ(0)", 0xc408),
    ("GEVNTCOUNT(0)", 0xc40c),
    ("DCFG", 0xc700),
    ("DCTL", 0xc704),
    ("DEVTEN", 0xc708),
    ("DSTS", 0xc70c),
];

fn read(addr: usize) -> u32 {
    // SAFETY: the addresses are the USB controller's and GRFs' registers,
    // mapped with the MMU off; the boot ROM has their clocks on, since it
    // is talking to the PC over this port.
    #[allow(unsafe_code)]
    unsafe {
        core::ptr::read_volatile(addr as *const u32)
    }
}

/// Prints the words in `base + from .. base + to` that are not zero.
fn dump(uart: &mut Uart2, name: &str, base: usize, from: usize, to: usize) {
    writeln!(uart, "{name} {base:#x}").ok();
    for off in (from..to).step_by(4) {
        let v = read(base + off);
        if v != 0 {
            writeln!(uart, "{off:04x}: {v:08x}").ok();
        }
    }
}

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} dram-usb-regs: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    for (name, off) in NAMED {
        writeln!(uart, "{name} = {:#010x}", read(DWC3 + off)).ok();
    }
    dump(&mut uart, "DWC3 fifo sizes", DWC3, 0xc300, 0xc3c0);
    dump(&mut uart, "DWC3 endpoints", DWC3, 0xc720, 0xc724);
    dump(&mut uart, "USB2PHY_GRF", USB2PHY_GRF, 0, 0x100);
    dump(&mut uart, "PIPE_GRF", PIPE_GRF, 0, 0x200);
    dump(&mut uart, "CRU gates", CRU, 0x300, 0x3a0);
    dump(&mut uart, "CRU resets", CRU, 0x400, 0x4a0);
    dump(&mut uart, "PMUCRU gates and resets", PMUCRU, 0x180, 0x220);
    uart.flush();
    // Last: if its clock is off, the read may hang.
    dump(&mut uart, "USB2PHY", USB2PHY, 0, 0x400);
    writeln!(uart, "dram-usb-regs: done").ok();
    // Back to the resident loader, if there is one.
    uart.flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    uart.flush();
    loader::exit();
}
