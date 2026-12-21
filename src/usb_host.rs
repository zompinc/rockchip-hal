//! The host port's USB controller, through usb-drivers' xHCI logic
//! ([`usb_host`]): this module is the RK3566's side of it.
//!
//! The ZERO 3W's second USB-C port is `usbhost`: a Synopsys DWC3 at
//! `0xfd000000` whose xHCI registers start at its base, behind the host port
//! of USB2 PHY 0 and, for USB 3, combo PHY 0. The boot ROM leaves it powered,
//! clocked and out of reset, but in device mode. [`power_up`] makes it a
//! USB 2 host: it turns its USB 3 port off in the pipe GRF (so combo PHY 0
//! needs no setting up), resets the core into host mode and sets its UTMI
//! to the PHY's 16 bits. It also opens DRAM to the controller's DMA, which
//! the boot ROM's DDR firewall keeps for secure masters. The PHY's host port
//! already takes its suspend control from the controller (`0x1d2` in its
//! GRF, as Linux leaves it).
//!
//! The driver is logic over three traits, which this module implements:
//! [`Xhci`] for the registers, [`Uncached`] for the memory the controller
//! walks, and [`Timer`] for its waits. The driver does no cache maintenance,
//! so its memory is the 2 MiB of DRAM that [`crate::mmu::enable`] maps
//! uncached ([`dram::UNCACHED`]).

#[cfg(target_arch = "aarch64")]
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

pub use ::usb_host;
use ::usb_host::{Clock, Dma, Registers};

use crate::{dram, mmio, mmu, timer};

/// The controller's registers.
const BASE: usize = 0xfd00_0000;
/// `GCTL`: bits 13:12 the port's role (1 host, 2 device), bit 11 the core's
/// soft reset.
const GCTL: usize = 0xc110;
const GCTL_PRTCAPDIR_MASK: u32 = 3 << 12;
const GCTL_PRTCAP_HOST: u32 = 1 << 12;
const GCTL_CORESOFTRESET: u32 = 1 << 11;
/// `GUSB2PHYCFG`: the USB 2 PHY's interface.
const GUSB2PHYCFG: usize = 0xc200;
/// Its UTMI width: 16 bits.
const PHYIF_16_BIT: u32 = 1 << 3;
/// Its turnaround time, in PHY clocks: bits 13:10.
const USBTRDTIM_MASK: u32 = 0xf << 10;
/// The turnaround a 16-bit UTMI needs.
const USBTRDTIM_16_BIT: u32 = 5 << 10;
/// The pipe GRF's `USB3OTG1_CON1`: `0x0181` turns the controller's USB 3
/// port off, `0x1100` (the boot ROM's) on; values from Linux's combo PHY
/// driver.
const PIPE_GRF_USB3OTG1_CON1: usize = 0xfdc5_0144;
const USB3_PORT_OFF: u16 = 0x0181;

/// The controller's registers, by offset from its base.
#[derive(Debug)]
pub struct Xhci;

impl Registers for Xhci {
    fn read32(&self, offset: u32) -> u32 {
        mmio::read(BASE + offset as usize)
    }

    fn write32(&mut self, offset: u32, value: u32) {
        mmio::write(BASE + offset as usize, value);
    }
}

/// Makes the controller a USB 2 host, ready for
/// [`usb_host::xhci::Controller::start`]: its USB 3 port off, then a
/// core reset into host mode.
pub fn power_up() {
    // The controller is a non-secure master.
    dram::open_firewall();
    mmio::write_masked(PIPE_GRF_USB3OTG1_CON1, 0xffff, USB3_PORT_OFF);
    let control = mmio::read(BASE + GCTL);
    mmio::write(BASE + GCTL, control | GCTL_CORESOFTRESET);
    timer::delay_us(1_000);
    // The PHY's UTMI is 16 bits wide (Linux's `utmi_wide`); the core comes
    // out of reset set for 8.
    let phy = mmio::read(BASE + GUSB2PHYCFG);
    mmio::write(
        BASE + GUSB2PHYCFG,
        (phy & !USBTRDTIM_MASK) | PHYIF_16_BIT | USBTRDTIM_16_BIT,
    );
    let control = (control & !(GCTL_PRTCAPDIR_MASK | GCTL_CORESOFTRESET)) | GCTL_PRTCAP_HOST;
    mmio::write(BASE + GCTL, control);
    timer::delay_us(1_000);
}

/// The uncached DRAM window ([`dram::UNCACHED`]), the controller's memory.
/// Its addresses are the processor's, since the MMU maps DRAM onto itself.
#[derive(Debug)]
pub struct Uncached {
    len: usize,
}

/// Whether the window has been taken.
static TAKEN: AtomicBool = AtomicBool::new(false);

impl Uncached {
    /// The window's first `len` bytes, once per program: `None` the second
    /// time, if `len` is more than the window, or while the MMU is off.
    /// DRAM must be mapped ([`crate::mmu::enable`]): without the MMU the
    /// window is Device memory, where the full-width copies fault.
    #[must_use]
    pub fn take(len: usize) -> Option<Self> {
        (len <= dram::UNCACHED_SIZE && mmu::is_enabled() && !TAKEN.swap(true, Ordering::AcqRel))
            .then_some(Self { len })
    }

    fn at(&self, offset: usize) -> usize {
        assert!(offset < self.len, "outside the controller's memory");
        dram::UNCACHED + offset
    }

    /// The address of `len` bytes at `offset`, all inside the window.
    fn span(&self, offset: usize, len: usize) -> usize {
        assert!(
            offset.checked_add(len).is_some_and(|end| end <= self.len),
            "outside the controller's memory"
        );
        dram::UNCACHED + offset
    }
}

/// A full-system data barrier.
#[cfg(target_arch = "aarch64")]
#[allow(unsafe_code)]
fn dsb() {
    // SAFETY: a barrier.
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// On the PC, for the unit tests: a fence stands in for the barrier.
#[cfg(not(target_arch = "aarch64"))]
fn dsb() {
    core::sync::atomic::fence(Ordering::SeqCst);
}

impl Dma for Uncached {
    fn len(&self) -> usize {
        self.len
    }

    fn read32(&self, offset: usize) -> u32 {
        // Volatile, as the controller writes it.
        mmio::read(self.at(offset))
    }

    fn write32(&mut self, offset: usize, value: u32) {
        mmio::write(self.at(offset), value);
    }

    #[allow(unsafe_code)]
    fn read8(&self, offset: usize) -> u8 {
        // SAFETY: a byte of the window, which `take` gave this value alone.
        unsafe { core::ptr::read_volatile(self.at(offset) as *const u8) }
    }

    #[allow(unsafe_code)]
    fn write8(&mut self, offset: usize, value: u8) {
        // SAFETY: as for `read8`.
        unsafe { core::ptr::write_volatile(self.at(offset) as *mut u8, value) }
    }

    // The window is Normal non-cacheable memory, not Device memory
    // ([`crate::mmu`]): a plain copy may use the widest loads and stores,
    // which is several times faster than a word at a time.
    #[allow(unsafe_code)]
    fn read_bytes(&self, offset: usize, bytes: &mut [u8]) {
        let from = self.span(offset, bytes.len());
        // SAFETY: inside the window, which `take` gave this value alone; a
        // caller reads what the controller finished writing, after the
        // controller said so.
        unsafe {
            core::ptr::copy_nonoverlapping(from as *const u8, bytes.as_mut_ptr(), bytes.len());
        }
    }

    #[allow(unsafe_code)]
    fn write_bytes(&mut self, offset: usize, bytes: &[u8]) {
        let to = self.span(offset, bytes.len());
        // SAFETY: as for `read_bytes`; `barrier` orders the copy before
        // the controller is told.
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), to as *mut u8, bytes.len()) }
    }

    fn device_address(&self, offset: usize) -> Option<u32> {
        (offset < self.len).then(|| u32::try_from(self.at(offset)).ok())?
    }

    fn barrier(&self) {
        dsb();
    }
}

/// The generic timer, for the driver's waits.
#[derive(Debug, Default)]
pub struct Timer;

impl Clock for Timer {
    fn now_nanos(&self) -> u64 {
        timer::ticks() * 1_000 / (timer::COUNTER_HZ / 1_000_000)
    }

    fn sleep_nanos(&mut self, nanos: u64) {
        timer::delay_us(nanos.div_ceil(1_000));
    }
}
