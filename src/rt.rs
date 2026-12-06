//! Boot code: the program's entry point and the `entry!` macro.
//!
//! `rockchip-run` sends the program to the boot ROM in MaskROM mode as the
//! first-stage code (request 0x471). The boot ROM loads it into the system
//! SRAM at 0xfdcc1000 and calls 0xfdcc1004 in `AArch64`, as it would Rockchip's
//! DDR init blob, with the MMU off: the first word is the slot for the `RK33`
//! magic of a boot image, so `_start` starts with a branch the boot ROM skips. `_start` sets its own stack, zeroes `.bss` and calls the
//! function named in `entry!`; the program never returns to the boot ROM. Any
//! other core that arrives here waits forever.

// `global_asm!` takes no attributes of its own, so the module opts in.
#![allow(unsafe_code)]

// SAFETY: the boot ROM calls this with nothing else running; the code only
// touches the stack and `.bss` the linker script reserves, then hands over to
// Rust.
core::arch::global_asm!(
    r#"
.section .text._start, "ax"
.global _start
_start:
    // The boot ROM enters at the next word; a jump there covers any caller
    // that starts here.
    b       0f
0:
    // The boot ROM calls this from its USB handling: keep its interrupts out.
    msr     daifset, #0xf
    // The Cortex-A55 numbers its cores in MPIDR's Aff1 (bits 15:8), not Aff0
    // as the A53 does.
    mrs     x0, mpidr_el1
    ubfx    x0, x0, #8, #8
    cbnz    x0, 3f

    adrp    x0, __stack_top
    add     x0, x0, :lo12:__stack_top
    mov     sp, x0

    adrp    x0, __bss_start
    add     x0, x0, :lo12:__bss_start
    adrp    x1, __bss_end
    add     x1, x1, :lo12:__bss_end
1:  cmp     x0, x1
    b.hs    2f
    stp     xzr, xzr, [x0], #16
    b       1b

2:  bl      __rockchip_hal_main

3:  wfe
    b       3b
"#
);

/// Names the program's entry function, of type `fn() -> !`.
///
/// ```ignore
/// rockchip_hal::entry!(main);
///
/// fn main() -> ! {
///     loop {}
/// }
/// ```
#[macro_export]
macro_rules! entry {
    ($path:path) => {
        // SAFETY: `_start` calls this symbol, and only this crate's macro
        // defines it, once per program.
        #[allow(unsafe_code)]
        #[doc(hidden)]
        #[unsafe(export_name = "__rockchip_hal_main")]
        pub extern "C" fn __rockchip_hal_main() -> ! {
            let f: fn() -> ! = $path;
            f()
        }
    };
}
