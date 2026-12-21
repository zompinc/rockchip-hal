//! Bare-metal drivers for the Rockchip RK3566 (4 x Cortex-A55), as found on
//! the Radxa ZERO 3W.
//!
//! The RK3566 is a cut-down RK3568. Rockchip's documentation, U-Boot and
//! Linux share most of their code and register maps between the two, and so
//! does this crate.
//!
//! Programs start in `AArch64` on core 0, called by the boot ROM after it
//! loads them over USB in MaskROM mode (see [`rt`]): into the system SRAM, or
//! into DRAM after Rockchip's DDR init blob.

#![no_std]
// On other targets the assembly panics (`board_asm!`) and drops its operands,
// so the code after it is unreachable there, and its operands go unused. The
// board's build still checks both.
#![cfg_attr(
    not(target_arch = "aarch64"),
    allow(unreachable_code, unused_variables, dead_code)
)]

/// `asm!` on the board. On other targets (the unit tests of crates built on
/// this one) the code compiles, but panics if it runs.
macro_rules! board_asm {
    ($($t:tt)*) => {{
        #[cfg(target_arch = "aarch64")]
        {
            core::arch::asm!($($t)*)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            crate::not_on_the_board()
        }
    }};
}

/// Stands in for the board's assembly on other targets. Unsafe only so that
/// the `unsafe` block around the assembly it replaces still has a use.
#[cfg(not(target_arch = "aarch64"))]
#[allow(unsafe_code)]
unsafe fn not_on_the_board() -> ! {
    unreachable!("only the board runs its assembly")
}

pub mod aic8800;
#[cfg(feature = "critical-section")]
mod critical;
pub mod cru;
pub mod dram;
pub mod exec;
pub mod fat32;
pub mod gic;
pub mod gpio;
pub mod grf;
pub mod i2c;
pub mod loader;
mod mmio;
pub mod mmu;
pub use usb_mtp as mtp;
// Android's accessory mode and USB audio earphones, on the host port:
// usb-drivers' usb-host, shared with the other boards.
#[cfg(feature = "usb-host")]
pub use ::usb_host::{aoa, uac};
pub mod net;
pub mod rk817;
pub mod rng;
#[cfg(feature = "rt")]
pub mod rt;
pub mod sd;
pub mod sdio;
pub mod sdmmc;
#[cfg(feature = "slots")]
pub mod slots;
pub mod timer;
pub mod typec;
pub mod uart;
#[cfg(feature = "usb-device")]
pub mod usb;
#[cfg(feature = "usb-host")]
pub mod usb_host;
pub mod wdt;
#[cfg(feature = "wpa")]
pub mod wpa;
