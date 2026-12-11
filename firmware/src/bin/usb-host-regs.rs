//! Prints the state the boot ROM leaves the host port's controller in
//! (`usbhost`, a DWC3 at `0xfd000000` in host mode, on the ZERO 3W's second
//! USB-C port): its power domain, clocks and reset, the pipe GRF that sets
//! its USB 3 port, and, only when all three allow it, its own registers. A
//! read of a controller that is powered off or gated hangs the bus. Only
//! reads.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    loader, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// The host port's DWC3 controller; its xHCI registers start at 0.
const HOST: usize = 0xfd00_0000;
/// The power controller: `PWR_DWN_ST` (bit 8 set: the pipe domain is off).
const PMU_PWR_DWN_ST: usize = 0xfdd9_0098;
/// `CRU_CLKGATE_CON10`: bits 0 `aclk_pipe`, 1 `pclk_pipe`, 12 `aclk_usb3otg1`,
/// 13 its reference clock, 14 its suspend clock; a set bit gates the clock.
const CRU_CLKGATE_CON10: usize = 0xfdd2_0300 + 10 * 4;
const GATES: u32 = (1 << 0) | (1 << 1) | (1 << 12) | (1 << 13) | (1 << 14);
/// `CRU_SOFTRST_CON9`: bit 5 holds the controller in reset.
const CRU_SOFTRST_CON9: usize = 0xfdd2_0400 + 9 * 4;
/// `CRU_SOFTRST_CON29`: bit 2 resets USB2 PHY 0's port to it.
const CRU_SOFTRST_CON29: usize = 0xfdd2_0400 + 29 * 4;
/// The pipe GRF: `0x104` the OTG controller's USB 3 port, `0x144` this one's
/// (`0x1100` on, `0x0181` off, as Linux's combo PHY driver writes them).
const PIPE_GRF: usize = 0xfdc5_0000;
/// USB2 PHY 0's GRF: the OTG port's half, then the host port's.
const USB2PHY_GRF: usize = 0xfdca_0000;

fn read(addr: usize) -> u32 {
    // SAFETY: GRF, CRU and PMU registers, which are always clocked, mapped
    // with the MMU off; the controller's only once `main` has seen its power,
    // clocks and reset allow it.
    #[allow(unsafe_code)]
    unsafe {
        core::ptr::read_volatile(addr as *const u32)
    }
}

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} usb-host-regs: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();
    let pd = read(PMU_PWR_DWN_ST);
    let gates = read(CRU_CLKGATE_CON10);
    let reset = read(CRU_SOFTRST_CON9);
    writeln!(
        uart,
        "PMU_PWR_DWN_ST {pd:#010x} (pipe {}), CLKGATE_CON10 {gates:#010x}, SOFTRST_CON9 \
         {reset:#010x}, SOFTRST_CON29 {:#010x}",
        if pd & (1 << 8) != 0 { "off" } else { "on" },
        read(CRU_SOFTRST_CON29),
    )
    .ok();
    writeln!(
        uart,
        "PIPE_GRF 0x104 {:#010x}, 0x144 {:#010x}",
        read(PIPE_GRF + 0x104),
        read(PIPE_GRF + 0x144)
    )
    .ok();
    writeln!(uart, "USB2PHY_GRF {USB2PHY_GRF:#x}").ok();
    for off in (0..0x200).step_by(4) {
        let v = read(USB2PHY_GRF + off);
        if v != 0 {
            writeln!(uart, "{off:04x}: {v:08x}").ok();
        }
    }
    if pd & (1 << 8) != 0 || gates & GATES != 0 || reset & (1 << 5) != 0 {
        writeln!(uart, "usb-host-regs: done; the controller is off, not read").ok();
    } else {
        let cap = read(HOST);
        writeln!(
            uart,
            "CAPLENGTH/HCIVERSION {cap:#010x}, HCSPARAMS1 {:#010x}, GSNPSID {:#010x}, GCTL \
             {:#010x}, GUSB2PHYCFG {:#010x}, GUSB3PIPECTL {:#010x}",
            read(HOST + 4),
            read(HOST + 0xc120),
            read(HOST + 0xc110),
            read(HOST + 0xc200),
            read(HOST + 0xc2c0),
        )
        .ok();
        let op = HOST + (cap & 0xff) as usize;
        writeln!(
            uart,
            "USBCMD {:#010x}, USBSTS {:#010x}",
            read(op),
            read(op + 4)
        )
        .ok();
        for port in 0..2 {
            writeln!(
                uart,
                "PORTSC{} {:#010x}",
                port + 1,
                read(op + 0x400 + port * 0x10)
            )
            .ok();
        }
        writeln!(uart, "usb-host-regs: done").ok();
    }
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
