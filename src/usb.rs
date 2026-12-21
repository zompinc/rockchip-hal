//! The OTG port's USB controller in device mode, through usb-drivers' DWC3
//! driver ([`dwc3_device`]): this module is the RK3566's side of it.
//!
//! The port's controller is a Synopsys DWC3 (`DWC_usb3` 3.00a) at
//! `0xfcc00000`, high speed only, behind an INNO USB2 PHY. The driver is
//! logic over three traits, which this module implements: [`Dwc3`] for the
//! registers, [`DmaArea`] for the memory the controller reads and writes,
//! and [`Timer`] for its waits.
//!
//! In MaskROM mode the boot ROM's own USB device is still running on the
//! controller when a program starts: the PHY already senses the PC (VBUS,
//! and the ID pin floating, so device mode) and the PC has given it an
//! address. The driver takes over only a stopped controller, so
//! [`stop_boot_rom_device`] stops it first; the PC then sees the boot ROM
//! leave, and the program's device arrive. `docs/usb.md` has the registers
//! Linux and the boot ROM leave.

#[cfg(target_arch = "aarch64")]
use core::arch::asm;
pub use dwc3_device;
use dwc3_device::{Clock, Dma, Registers};

use crate::{mmio, mmu, timer};

pub mod audio;
pub use usb_hand_back as hand_back;
pub use usb_mtp::link as mtp;
pub mod serial;

/// The controller's registers.
const BASE: usize = 0xfcc0_0000;

const GEVNTCOUNT: usize = 0xc40c;
const DCTL: usize = 0xc704;
const DSTS: usize = 0xc70c;
/// `DCTL`: run.
const DCTL_RUN_STOP: u32 = 1 << 31;
/// `DCTL`: the device core's soft reset, cleared by the core when done.
const DCTL_CSFTRST: u32 = 1 << 30;
/// `GCTL`: bits 13:12 the port's role, 2 for device.
const GCTL: usize = 0xc110;
const GCTL_PRTCAPDIR_MASK: u32 = 3 << 12;
const GCTL_PRTCAP_DEVICE: u32 = 2 << 12;
/// `DSTS`: the device controller has halted.
const DSTS_DEVCTRLHLT: u32 = 1 << 22;
/// `GEVNTCOUNT`: bytes of events waiting.
const GEVNTCOUNT_MASK: u32 = 0xffff;
/// `GUSB2PHYCFG`: the USB 2 PHY's interface.
const GUSB2PHYCFG: usize = 0xc200;
/// `GUSB2PHYCFG`: a 16-bit UTMI.
const PHYIF_16_BIT: u32 = 1 << 3;
/// `GUSB2PHYCFG`: the turnaround time, in PHY clocks.
const USBTRDTIM_MASK: u32 = 0xf << 10;
/// `GUSB2PHYCFG`: the turnaround time for a 16-bit UTMI.
const USBTRDTIM_16_BIT: u32 = 5 << 10;
/// `GUCTL1`.
const GUCTL1: usize = 0xc11c;
/// `GUCTL1`: run the USB 3 clock domain from the USB 2 PHY's clock, as
/// with no USB 3 PHY clock it has none (Linux's
/// `DWC3_GUCTL1_DEV_FORCE_20_CLK_FOR_30_CLK`).
const GUCTL1_FORCE_20_CLK_FOR_30_CLK: u32 = 1 << 26;
/// `GUSB3PIPECTL(0)`.
const GUSB3PIPECTL: usize = 0xc2c0;
/// `GUSB3PIPECTL`: let the USB 3 PHY suspend.
const GUSB3PIPECTL_SUSPHY: u32 = 1 << 17;
/// The USB2 PHY's GRF, `CON2` of the OTG port.
const USB2PHY_GRF_CON2: usize = 0xfdca_0008;
/// The boot ROM's value for it in MaskROM mode, bits 15:14.
const USB2PHY_CON2_BOOT_ROM: u16 = 0xc000;
/// `PIPE_GRF_USB3OTG0_CON1`: the OTG controller's USB 3 port.
const PIPE_GRF_USB3OTG0_CON1: usize = 0xfdc5_0104;
/// That register's low half: the USB 3 port off, USB 2 alone (Linux's
/// `rockchip,dis-u3otg0-port`), as `usb_host` does for the host port.
const USB3_PORT_OFF: u16 = 0x0181;
/// How long the boot ROM's device may take to halt.
const HALT_PATIENCE_US: u64 = 100_000;

/// The DWC3's registers, by offset from its base.
#[derive(Debug)]
pub struct Dwc3;

impl Registers for Dwc3 {
    fn read32(&self, offset: u32) -> u32 {
        mmio::read(BASE + offset as usize)
    }

    fn write32(&mut self, offset: u32, value: u32) {
        mmio::write(BASE + offset as usize, value);
    }
}

/// Sets the controller up for its PHY as the boot ROM does in MaskROM
/// mode: on a 16-bit UTMI (Linux's `utmi_wide`), its USB 3 clock domain
/// on the USB 2 PHY's clock, the USB 3 PHY free to suspend, and the
/// boot ROM's `CON2` in the PHY's GRF. Booted from an SD card the boot
/// ROM never starts its USB, the core is as reset left it, and the PC
/// sees a device attach that answers nothing. Call it after
/// [`stop_boot_rom_device`], before the driver starts; the driver keeps these.
pub fn set_up_phy() {
    mmio::write_masked(PIPE_GRF_USB3OTG0_CON1, 0xffff, USB3_PORT_OFF);
    mmio::write_masked(
        USB2PHY_GRF_CON2,
        USB2PHY_CON2_BOOT_ROM,
        USB2PHY_CON2_BOOT_ROM,
    );
    let guctl1 = mmio::read(BASE + GUCTL1);
    mmio::write(BASE + GUCTL1, guctl1 | GUCTL1_FORCE_20_CLK_FOR_30_CLK);
    let pipe = mmio::read(BASE + GUSB3PIPECTL);
    mmio::write(BASE + GUSB3PIPECTL, pipe | GUSB3PIPECTL_SUSPHY);
    let phy = mmio::read(BASE + GUSB2PHYCFG);
    mmio::write(
        BASE + GUSB2PHYCFG,
        (phy & !USBTRDTIM_MASK) | PHYIF_16_BIT | USBTRDTIM_16_BIT,
    );
}

/// Stops the device the boot ROM, or an earlier program, runs on the
/// controller: clears the run bit, takes the events it writes meanwhile (it
/// does not halt with events counted; they go to the boot ROM's buffer in
/// SRAM, unread) and waits for the halt. Does nothing if it is already
/// halted.
///
/// A device whose transfers nobody ended may not halt at all (the resident
/// loader's, once, with a request from the PC in flight). Then the device
/// core is soft-reset (`DCTL.CSFTRST`), which leaves it halted, and put back
/// in device mode; the PC sees the device leave.
///
/// # Errors
///
/// `DSTS` if the controller did not halt even after the reset.
pub fn stop_boot_rom_device() -> Result<(), u32> {
    let control = mmio::read(BASE + DCTL);
    mmio::write(BASE + DCTL, control & !DCTL_RUN_STOP);
    if wait_for_halt().is_ok() {
        return Ok(());
    }
    let gctl = mmio::read(BASE + GCTL);
    mmio::write(BASE + DCTL, DCTL_CSFTRST);
    let until = timer::now_us() + HALT_PATIENCE_US;
    while mmio::read(BASE + DCTL) & DCTL_CSFTRST != 0 && timer::now_us() < until {}
    mmio::write(
        BASE + GCTL,
        (gctl & !GCTL_PRTCAPDIR_MASK) | GCTL_PRTCAP_DEVICE,
    );
    wait_for_halt()
}

/// Takes events and waits for `DSTS` to say the device halted.
fn wait_for_halt() -> Result<(), u32> {
    let until = timer::now_us() + HALT_PATIENCE_US;
    loop {
        let waiting = mmio::read(BASE + GEVNTCOUNT) & GEVNTCOUNT_MASK;
        if waiting != 0 {
            mmio::write(BASE + GEVNTCOUNT, waiting);
        }
        let status = mmio::read(BASE + DSTS);
        if status & DSTS_DEVCTRLHLT != 0 {
            return Ok(());
        }
        if timer::now_us() > until {
            return Err(status);
        }
    }
}

/// The memory the controller reads and writes, in DRAM mapped write-back
/// cached ([`mmu::enable`]): every hand-off is a clean or an invalidate to
/// the point of coherency. The addresses the controller uses are the
/// processor's, since the MMU maps DRAM onto itself.
#[derive(Debug)]
pub struct DmaArea {
    area: &'static mut [u8],
}

impl DmaArea {
    /// The area, which must be page-aligned, in DRAM, at least
    /// [`dwc3_device::layout::AREA_BYTES`] long, and used for nothing else.
    #[must_use]
    pub fn new(area: &'static mut [u8]) -> Self {
        Self { area }
    }

    fn at(&self, offset: usize) -> usize {
        self.area.as_ptr() as usize + offset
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
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
}

impl Dma for DmaArea {
    fn len(&self) -> usize {
        self.area.len()
    }

    fn read32(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.area[offset..offset + 4].try_into().unwrap())
    }

    fn write32(&mut self, offset: usize, value: u32) {
        self.area[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn read8(&self, offset: usize) -> u8 {
        self.area[offset]
    }

    fn write8(&mut self, offset: usize, value: u8) {
        self.area[offset] = value;
    }

    fn clean(&mut self, offset: usize, len: usize) {
        // `dc civac` cleans, and the lines being the processor's to write
        // until now, dropping them as well loses nothing.
        mmu::clean_to_poc(self.at(offset), len);
    }

    fn invalidate(&mut self, offset: usize, len: usize) {
        // The register read that said the controller wrote comes before the
        // maintenance; the layout gives the controller's writes lines the
        // processor never dirties, so the clean in `dc civac` writes nothing.
        dsb();
        mmu::clean_to_poc(self.at(offset), len);
    }

    fn device_address(&self, offset: usize) -> Option<u64> {
        (offset < self.area.len()).then(|| self.at(offset) as u64)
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
