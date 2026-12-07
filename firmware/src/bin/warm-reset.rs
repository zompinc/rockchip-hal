//! Resets core 0 alone and has it come back into this program instead of
//! the boot ROM, three times; then, if built with `WARM_RESET_GLOBAL` set,
//! resets the whole chip the same way, to see whether the redirection
//! survives that too.
//!
//! The redirection is upstream TF-A's for the RK3568
//! (`plat/rockchip/rk3568/drivers/pmu/pmu.c`): bits 12:11 of
//! `PMU_SGRF_SOC_CON1` choose what a core starts in after a reset, `00` the
//! boot ROM, `01` the PMU SRAM, `10` the system SRAM. TF-A sets `01` and
//! resets core 0 through `RMR_EL3` (a warm reset) to start BL31 again
//! without the boot ROM. Here a four-instruction trampoline at the start of
//! the PMU SRAM sets a stack and jumps back into this program, which stays
//! in the system SRAM: a core reset leaves memory and the peripherals alone.

#![no_std]
#![no_main]

use core::{arch::asm, fmt::Write, ptr};
use rockchip_hal::{
    timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// The PMU's secure GRF: `SOC_CON1` holds the remap.
const PMU_SGRF_SOC_CON1: usize = 0xfdc0_0004;
/// Remap to the PMU SRAM (bits 12:11 = `01`, with their write mask).
const REMAP_PMU_SRAM: u32 = 0x1800_0800;
/// Remap back to the boot ROM.
const REMAP_BOOT_ROM: u32 = 0x1800_0000;
/// The PMU SRAM, where a remapped core starts.
const PMU_SRAM: usize = 0xfdcd_0000;
/// The top of the system SRAM: the stack after a reset.
const STACK_TOP: u64 = 0xfdcd_0000;
/// `RMR_EL3`: request a warm reset (RR, bit 1), into `AArch64` (AA64, bit 0).
const RMR_RESET_AARCH64: u64 = 0b11;
/// Core resets before the program stops.
const PASSES: u32 = 3;

/// Passes so far. In `.bss`, zeroed by `_start` on the first start only: a
/// warm reset comes back through [`after_reset`], not `_start`.
static mut PASSES_DONE: u32 = 0;
/// When the last reset was asked for, in counter ticks; the system counter
/// runs on through a core reset.
static mut RESET_AT: u64 = 0;

fn write_word(addr: usize, value: u32) {
    // SAFETY: the PMU SRAM and the PMU SGRF, mapped with the MMU off.
    #[allow(unsafe_code)]
    unsafe {
        ptr::write_volatile(addr as *mut u32, value);
    }
}

fn read_word(addr: usize) -> u32 {
    // SAFETY: as for `write_word`.
    #[allow(unsafe_code)]
    unsafe {
        ptr::read_volatile(addr as *const u32)
    }
}

/// Writes the trampoline: `ldr x1, target; ldr x2, stack; mov sp, x2;
/// br x1`, then the two addresses.
fn write_trampoline() {
    let target = after_reset as extern "C" fn() -> ! as usize as u64;
    let code: [u32; 4] = [
        0x5800_0081, // ldr x1, #0x10
        0x5800_00a2, // ldr x2, #0x14 (from 0x04: 0x18)
        0x9100_005f, // mov sp, x2
        0xd61f_0020, // br x1
    ];
    for (i, word) in code.iter().enumerate() {
        write_word(PMU_SRAM + i * 4, *word);
    }
    for (i, value) in [target, STACK_TOP].iter().enumerate() {
        #[allow(clippy::cast_possible_truncation, reason = "halves of a u64")]
        {
            write_word(PMU_SRAM + 0x10 + i * 8, *value as u32);
            write_word(PMU_SRAM + 0x14 + i * 8, (*value >> 32) as u32);
        }
    }
}

/// Resets core 0 with the remap set, through `RMR_EL3`.
fn core_reset() -> ! {
    write_word(PMU_SGRF_SOC_CON1, REMAP_PMU_SRAM);
    // SAFETY: records the time, then asks for the core's warm reset; the
    // core restarts in the trampoline.
    #[allow(unsafe_code)]
    unsafe {
        ptr::write_volatile(ptr::addr_of_mut!(RESET_AT), timer::ticks());
        asm!(
            "dsb sy",
            "msr rmr_el3, {rmr}",
            "isb",
            "2: wfi",
            "b 2b",
            rmr = in(reg) RMR_RESET_AARCH64,
            options(noreturn, nostack),
        );
    }
}

/// Where the trampoline lands after a core reset.
extern "C" fn after_reset() -> ! {
    // The counter's frequency register is reset with the core.
    timer::init();
    // SAFETY: one core; nothing else touches the two statics.
    #[allow(unsafe_code)]
    let (pass, at) = unsafe {
        let pass = ptr::read_volatile(ptr::addr_of!(PASSES_DONE)) + 1;
        ptr::write_volatile(ptr::addr_of_mut!(PASSES_DONE), pass);
        (pass, ptr::read_volatile(ptr::addr_of!(RESET_AT)))
    };
    let us = (timer::ticks() - at) / (timer::COUNTER_HZ / 1_000_000);
    let mut uart = Uart2::steal();
    writeln!(
        uart,
        "warm-reset: back in the program after core reset {pass}, {us} us, EL{}, remap {:#x}",
        timer::current_el(),
        read_word(PMU_SGRF_SOC_CON1) >> 11 & 3,
    )
    .ok();
    if pass < PASSES {
        core_reset();
    }
    if pass > PASSES {
        writeln!(uart, "warm-reset: the remap survived the global reset").ok();
    } else if option_env!("WARM_RESET_GLOBAL").is_some() {
        writeln!(uart, "warm-reset: now a global reset with the remap set").ok();
        uart.flush();
        write_word(PMU_SGRF_SOC_CON1, REMAP_PMU_SRAM);
        rockchip_hal::cru::reset();
    }
    write_word(PMU_SGRF_SOC_CON1, REMAP_BOOT_ROM);
    writeln!(uart, "warm-reset: done").ok();
    idle();
}

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} warm-reset: EL{}, remap {:#x}",
        env!("FIRMWARE_VERSION"),
        timer::current_el(),
        read_word(PMU_SGRF_SOC_CON1) >> 11 & 3,
    )
    .ok();
    write_trampoline();
    writeln!(
        uart,
        "warm-reset: trampoline at {PMU_SRAM:#x} reads {:#010x}, resetting core 0",
        read_word(PMU_SRAM)
    )
    .ok();
    uart.flush();
    core_reset();
}

fn idle() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    idle();
}
