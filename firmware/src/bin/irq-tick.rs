//! Interrupts, step 1: turns on the MMU and caches, sets up the GIC and
//! takes the secure physical timer's interrupt every 100 ms, sleeping in
//! `wfi` between them. Prints each tenth tick with the time it arrived, then
//! `irq-tick: done` and the average period after 50 ticks, or
//! `irq-tick: failed` if none come.

#![no_std]
#![no_main]

use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};
use rockchip_hal::{
    gic, mmu, timer,
    uart::{CONSOLE_BAUD, Uart2},
};

rockchip_hal::entry!(main);

/// The timer period, in counter ticks: 100 ms.
const PERIOD: u64 = timer::COUNTER_HZ / 10;
const TICKS: u32 = 50;

static COUNT: AtomicU32 = AtomicU32::new(0);
/// Interrupts that were not the timer's.
static OTHER: AtomicU32 = AtomicU32::new(0);

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} irq-tick at EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();

    // Caches on, and atomics that work: the program runs from SRAM, and
    // DRAM is not set up.
    let before = spin_us();
    mmu::enable(false);
    writeln!(
        uart,
        "MMU on: {}; a busy loop took {before} us before, {} us after",
        mmu::is_enabled(),
        spin_us()
    )
    .ok();

    writeln!(uart, "GIC before: {:08x?}", gic::state()).ok();
    if let Err(e) = gic::init() {
        writeln!(
            uart,
            "irq-tick: failed, GIC init {e:?}: {:08x?}",
            gic::state()
        )
        .ok();
        halt();
    }
    writeln!(uart, "GIC set up: {:08x?}", gic::state()).ok();
    gic::set_handler(on_interrupt);
    gic::enable(gic::SECURE_TIMER);
    start_timer();
    // Before unmasking: the timer should fire and the GIC see it pending.
    timer::delay_us(150_000);
    writeln!(
        uart,
        "after 150 ms: timer control {:#x}, pending at GIC {}",
        timer_control(),
        gic::is_pending(gic::SECURE_TIMER)
    )
    .ok();
    gic::unmask();
    writeln!(uart, "unmasked").ok();

    let start = timer::ticks();
    let mut shown = 0;
    loop {
        gic::wait();
        let n = COUNT.load(Ordering::Relaxed);
        if n >= shown + 10 {
            shown = n;
            writeln!(uart, "tick {n} at {} ms", timer::now_us() / 1000).ok();
        }
        if n >= TICKS {
            let period_us =
                (timer::ticks() - start) / u64::from(n) / (timer::COUNTER_HZ / 1_000_000);
            writeln!(
                uart,
                "irq-tick: done, {n} ticks, {period_us} us apart, {} other interrupt(s)",
                OTHER.load(Ordering::Relaxed)
            )
            .ok();
            break;
        }
        if timer::ticks() - start > 20 * PERIOD * u64::from(TICKS) {
            writeln!(uart, "irq-tick: failed, {n} ticks").ok();
            break;
        }
    }
    gic::mask();
    halt();
}

/// Times a fixed busy loop, to see the caches at work.
fn spin_us() -> u64 {
    let start = timer::now_us();
    let mut x = 0u32;
    for i in 0..1_000_000u32 {
        x = core::hint::black_box(x.wrapping_add(i));
    }
    core::hint::black_box(x);
    timer::now_us() - start
}

fn halt() -> ! {
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

/// Starts the secure physical timer, `PERIOD` from now.
#[allow(unsafe_code)]
fn start_timer() {
    // SAFETY: programs the secure physical timer, which only this program
    // uses; CNTPS_CTL_EL1 = 1 enables it with its interrupt unmasked.
    unsafe {
        asm!(
            "msr cntps_tval_el1, {p}",
            "mov {t}, #1",
            "msr cntps_ctl_el1, {t}",
            "isb",
            p = in(reg) PERIOD,
            t = out(reg) _,
            options(nomem, nostack),
        );
    }
}

/// `CNTPS_CTL_EL1`: enable (bit 0), interrupt mask (1), condition met (2).
#[allow(unsafe_code)]
fn timer_control() -> u64 {
    let value: u64;
    // SAFETY: reads a system register.
    unsafe { asm!("mrs {}, cntps_ctl_el1", out(reg) value, options(nomem, nostack)) };
    value
}

fn on_interrupt(intid: u32) {
    if intid == gic::SECURE_TIMER {
        // Needs the MMU on: with it off the exclusive accesses fault.
        COUNT.fetch_add(1, Ordering::Relaxed);
        // Reloading the timer clears its interrupt condition.
        start_timer();
    } else {
        OTHER.fetch_add(1, Ordering::Relaxed);
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}
