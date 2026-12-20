//! The interrupt controller: an Arm GIC-600 (`GICv3`), driven from EL3 on core
//! 0.
//!
//! Programs run at EL3 in the Secure state (see [`crate::rt`]), so every
//! interrupt here is put in Group 0, which the GIC signals as FIQ, and
//! `SCR_EL3.FIQ` routes FIQs to EL3. [`init`] takes over whatever the boot
//! ROM left: affinity routing on, everything disabled and sent to core 0,
//! one priority for all. [`set_handler`] names the function the FIQ vector
//! calls for each interrupt; [`enable`] turns one on and [`unmask`] lets
//! them in. Register layout from Arm's `GICv3` architecture specification;
//! addresses from Linux's `rk356x-base.dtsi`.

use core::sync::atomic::{AtomicUsize, Ordering};

use crate::mmio;

/// The distributor.
pub const GICD_BASE: usize = 0xFD40_0000;
/// The redistributors, one 128 KiB pair of frames per core.
pub const GICR_BASE: usize = 0xFD46_0000;

/// INTID of the secure physical timer (`CNTPS`), a PPI.
pub const SECURE_TIMER: u32 = 29;
/// INTID of UART1, an SPI (Linux's `GIC_SPI 117`).
pub const UART1: u32 = 32 + 117;

const GICD_CTLR: usize = GICD_BASE;
const GICD_TYPER: usize = GICD_BASE + 0x04;
const GICD_IGROUPR: usize = GICD_BASE + 0x080;
const GICD_ISENABLER: usize = GICD_BASE + 0x100;
const GICD_ICENABLER: usize = GICD_BASE + 0x180;
const GICD_ICPENDR: usize = GICD_BASE + 0x280;
const GICD_IPRIORITYR: usize = GICD_BASE + 0x400;
const GICD_IGRPMODR: usize = GICD_BASE + 0xD00;
const GICD_IROUTER: usize = GICD_BASE + 0x6000;
/// `GICD_CTLR` in the Secure view: `EnableGrp0` (bit 0), `ARE_S` (bit 4),
/// `RWP` (bit 31, a write is still taking effect).
const CTLR_ENABLE_GRP0: u32 = 1 << 0;
const CTLR_ARE_S: u32 = 1 << 4;
const CTLR_RWP: u32 = 1 << 31;

// Core 0's redistributor: the control frame, then the SGI and PPI frame.
const GICR_WAKER: usize = GICR_BASE + 0x14;
/// `GICR_PWRR`, the GIC-600's redistributor power register: `RDPD` (bit 0)
/// asks for the redistributor off; `RDGPD` and `RDGPO` (bits 2 and 3) are
/// set together once its group has finished powering down or up.
const GICR_PWRR: usize = GICR_BASE + 0x24;
const PWRR_RDPD: u32 = 1 << 0;
const PWRR_RDGPD: u32 = 1 << 2;
const PWRR_RDGPO: u32 = 1 << 3;
const GICR_SGI: usize = GICR_BASE + 0x1_0000;
const GICR_IGROUPR0: usize = GICR_SGI + 0x080;
const GICR_ISENABLER0: usize = GICR_SGI + 0x100;
const GICR_ICENABLER0: usize = GICR_SGI + 0x180;
const GICR_ICPENDR0: usize = GICR_SGI + 0x280;
const GICR_IPRIORITYR: usize = GICR_SGI + 0x400;
const GICR_IGRPMODR0: usize = GICR_SGI + 0xD00;
/// `GICR_WAKER`: `ProcessorSleep` (bit 1) and `ChildrenAsleep` (bit 2).
const WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;

/// The priority every interrupt gets: all equal, none preempts another.
const PRIORITY: u8 = 0x80;
/// The first INTID that is not an interrupt: 1020-1023 are special.
#[cfg(feature = "rt")]
const SPECIAL: u32 = 1020;

/// The handler the FIQ vector calls, as a `fn(u32)` address; 0 for none.
static HANDLER: AtomicUsize = AtomicUsize::new(0);

/// A wait in [`init`] that did not end: which one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stuck(pub &'static str);

/// Sets up the distributor, core 0's redistributor and its CPU interface,
/// with every interrupt disabled, in Group 0, routed to core 0, at one
/// priority. Interrupts stay masked at the core until [`unmask`].
///
/// # Errors
///
/// A register the GIC should have updated within 10 ms did not change.
pub fn init() -> Result<(), Stuck> {
    // The distributor: off, then affinity routing and Group 0 on.
    mmio::write(GICD_CTLR, 0);
    wait_rwp("distributor off")?;
    mmio::write(GICD_CTLR, CTLR_ARE_S | CTLR_ENABLE_GRP0);
    wait_rwp("distributor on")?;

    // SPIs: `ITLinesNumber` (bits 4:0) counts them in 32s.
    let lines = 32 * ((mmio::read(GICD_TYPER) & 0x1F) + 1);
    for n in (32..lines).step_by(32) {
        let word = (n / 32) as usize * 4;
        mmio::write(GICD_ICENABLER + word, !0);
        mmio::write(GICD_ICPENDR + word, !0);
        mmio::write(GICD_IGROUPR + word, 0);
        mmio::write(GICD_IGRPMODR + word, 0);
    }
    for n in 32..lines {
        set_priority(GICD_IPRIORITYR, n);
        // Aff3.Aff2.Aff1.Aff0 all 0: core 0.
        let router = GICD_IROUTER + n as usize * 8;
        mmio::write(router, 0);
        mmio::write(router + 4, 0);
    }
    wait_rwp("SPIs")?;

    // Core 0's redistributor: powered (a GIC-600 step, as Trusted
    // Firmware-A's `gic600_pwr_on`), awake, its SGIs and PPIs off, in
    // Group 0.
    wait_until("redistributor power settles", || {
        let pwrr = mmio::read(GICR_PWRR);
        // Powering down or up: one of the two group bits set, not both.
        (pwrr & PWRR_RDGPD == 0) == (pwrr & PWRR_RDGPO == 0)
    })?;
    mmio::write(GICR_PWRR, 0);
    wait_until("redistributor power on", || {
        mmio::read(GICR_PWRR) & PWRR_RDPD == 0
    })?;
    mmio::write(GICR_WAKER, mmio::read(GICR_WAKER) & !WAKER_PROCESSOR_SLEEP);
    wait_until("redistributor wake", || {
        mmio::read(GICR_WAKER) & WAKER_CHILDREN_ASLEEP == 0
    })?;
    mmio::write(GICR_ICENABLER0, !0);
    mmio::write(GICR_ICPENDR0, !0);
    mmio::write(GICR_IGROUPR0, 0);
    mmio::write(GICR_IGRPMODR0, 0);
    for n in 0..32 {
        set_priority(GICR_IPRIORITYR, n);
    }

    cpu_interface_on();
    Ok(())
}

/// Sets INTID `n`'s byte in a priority register array.
fn set_priority(base: usize, n: u32) {
    let addr = base + (n as usize & !3);
    let shift = (n % 4) * 8;
    let word = mmio::read(addr) & !(0xFF << shift);
    mmio::write(addr, word | u32::from(PRIORITY) << shift);
}

/// Waits until a write to `GICD_CTLR` or an enable register has taken
/// effect.
fn wait_rwp(step: &'static str) -> Result<(), Stuck> {
    wait_until(step, || mmio::read(GICD_CTLR) & CTLR_RWP == 0)
}

/// Polls `done` for up to 10 ms.
fn wait_until(step: &'static str, mut done: impl FnMut() -> bool) -> Result<(), Stuck> {
    let end = crate::timer::now_us() + 10_000;
    while !done() {
        if crate::timer::now_us() > end {
            return Err(Stuck(step));
        }
    }
    Ok(())
}

/// The registers [`init`] waits on, for diagnostics: `GICD_CTLR`,
/// `GICD_TYPER`, `GICR_PWRR`, `GICR_WAKER` and the low word of
/// `GICR_TYPER`.
#[must_use]
pub fn state() -> [u32; 5] {
    [
        mmio::read(GICD_CTLR),
        mmio::read(GICD_TYPER),
        mmio::read(GICR_PWRR),
        mmio::read(GICR_WAKER),
        mmio::read(GICR_BASE + 0x08),
    ]
}

/// Turns on core 0's CPU interface through its system registers, accepts
/// every priority, enables Group 0, and routes FIQs to EL3.
#[allow(unsafe_code)]
fn cpu_interface_on() {
    // SAFETY: these system registers only configure how interrupts reach
    // this core, which no other code here relies on; interrupts stay masked
    // in DAIF throughout.
    unsafe {
        board_asm!(
            // ICC_SRE_EL3: system register interface (SRE), FIQ and IRQ
            // bypass off (DFB, DIB), lower levels may use it (Enable).
            "mov {t}, #0xF",
            "msr icc_sre_el3, {t}",
            "isb",
            "mov {t}, #0xFF",
            "msr icc_pmr_el1, {t}",
            "msr icc_bpr0_el1, xzr",
            "mov {t}, #1",
            "msr icc_igrpen0_el1, {t}",
            // SCR_EL3.FIQ (bit 2): FIQs are taken to EL3.
            "mrs {t}, scr_el3",
            "orr {t}, {t}, #4",
            "msr scr_el3, {t}",
            "isb",
            t = out(reg) _,
            options(nostack),
        );
    }
}

/// Names the function to call for each interrupt, with its INTID. It runs
/// in the FIQ handler with interrupts masked, so it must be short.
pub fn set_handler(handler: fn(u32)) {
    HANDLER.store(handler as usize, Ordering::Release);
}

/// Enables INTID `intid`: an SGI or PPI (below 32) on core 0, or an SPI.
pub fn enable(intid: u32) {
    let bit = 1 << (intid % 32);
    if intid < 32 {
        mmio::write(GICR_ISENABLER0, bit);
    } else {
        mmio::write(GICD_ISENABLER + (intid / 32) as usize * 4, bit);
    }
}

/// Whether INTID `intid` is pending at the GIC.
#[must_use]
pub fn is_pending(intid: u32) -> bool {
    let bit = 1 << (intid % 32);
    let word = if intid < 32 {
        mmio::read(GICR_SGI + 0x200)
    } else {
        mmio::read(GICD_BASE + 0x200 + (intid / 32) as usize * 4)
    };
    word & bit != 0
}

/// Disables INTID `intid`.
pub fn disable(intid: u32) {
    let bit = 1 << (intid % 32);
    if intid < 32 {
        mmio::write(GICR_ICENABLER0, bit);
    } else {
        mmio::write(GICD_ICENABLER + (intid / 32) as usize * 4, bit);
        // The write takes effect within a few cycles; nothing to report if
        // it were slow.
        let _ = wait_rwp("disable");
    }
}

/// Lets interrupts reach this core: clears the FIQ mask in DAIF.
#[allow(unsafe_code)]
pub fn unmask() {
    // SAFETY: only unmasks FIQs; the vector table `rt` installs handles
    // them.
    unsafe { board_asm!("msr daifclr, #1", options(nomem, nostack)) };
}

/// Keeps interrupts from this core: sets the FIQ mask in DAIF.
#[allow(unsafe_code)]
pub fn mask() {
    // SAFETY: only masks FIQs.
    unsafe { board_asm!("msr daifset, #1", options(nomem, nostack)) };
}

/// Waits for an interrupt (`wfi`); returns after it has been handled, or
/// at once if one is pending while masked.
#[allow(unsafe_code)]
pub fn wait() {
    // SAFETY: `wfi` only pauses the core.
    unsafe { board_asm!("wfi", options(nomem, nostack)) };
}

/// Called by the FIQ vector in [`crate::rt`]: acknowledges each pending
/// Group 0 interrupt, calls the handler with its INTID, and ends it.
#[cfg(feature = "rt")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "C" fn __rockchip_hal_fiq() {
    loop {
        let iar: u64;
        // SAFETY: reading ICC_IAR0_EL1 acknowledges the highest priority
        // pending Group 0 interrupt; it is ended below.
        unsafe { board_asm!("mrs {}, icc_iar0_el1", out(reg) iar, options(nomem, nostack)) };
        let intid = (iar & 0xFF_FFFF) as u32;
        if intid >= SPECIAL {
            return;
        }
        let handler = HANDLER.load(Ordering::Acquire);
        if handler != 0 {
            // SAFETY: only `set_handler` stores here, from a `fn(u32)`.
            let handler: fn(u32) = unsafe { core::mem::transmute(handler) };
            handler(intid);
        }
        // SAFETY: ends the interrupt acknowledged above.
        unsafe { board_asm!("msr icc_eoir0_el1, {}", in(reg) iar, options(nomem, nostack)) };
    }
}
