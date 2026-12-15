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
    // Whatever called this left a value in x0: keep it for `boot_arg`.
    mov     x19, x0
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

2:  adrp    x0, {boot_arg}
    str     x19, [x0, :lo12:{boot_arg}]

    // Exceptions and interrupts at EL3 go to the table below.
    adrp    x0, __rockchip_hal_vectors
    add     x0, x0, :lo12:__rockchip_hal_vectors
    msr     vbar_el3, x0
    isb
    bl      __rockchip_hal_main

3:  wfe
    b       3b
"#,
    boot_arg = sym BOOT_ARG,
);

/// What `x0` held when `_start` was called, stored after `.bss` is zeroed.
static mut BOOT_ARG: u64 = 0;

/// What the caller of `_start` left in `x0`: a value from whoever started
/// the program, such as ab-boot's `handoff` value when the resident loader
/// boots a slot. The boot ROM leaves something meaningless.
#[must_use]
pub fn boot_arg() -> u64 {
    // SAFETY: written once by `_start`, before any Rust code runs.
    unsafe { core::ptr::addr_of!(BOOT_ARG).read_volatile() }
}

// SAFETY: the vector table and its entries only save and restore the
// caller-saved registers around calls into Rust, and return with `eret` to
// where the exception was taken.
core::arch::global_asm!(
    r#"
// Saves the registers a call may change, calls a Rust function, puts them
// back and returns from the exception. The target is soft-float, so no
// FP/SIMD registers are in use.
.macro rockchip_hal_fiq_entry
    sub     sp, sp, #176
    stp     x0, x1, [sp, #0]
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x29, [sp, #144]
    str     x30, [sp, #160]
    bl      __rockchip_hal_fiq
    ldp     x0, x1, [sp, #0]
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x29, [sp, #144]
    ldr     x30, [sp, #160]
    add     sp, sp, #176
    eret
.endm

// Any other exception is a bug: report its kind and syndrome, never return.
.macro rockchip_hal_fatal kind
    mov     x0, #\kind
    mrs     x1, esr_el3
    mrs     x2, elr_el3
    mrs     x3, far_el3
    b       __rockchip_hal_exception
.endm

.section .text.vectors, "ax"
.balign 0x800
.global __rockchip_hal_vectors
__rockchip_hal_vectors:
// Current EL with SP_EL0: synchronous, IRQ, FIQ, SError.
.balign 0x80
    rockchip_hal_fatal 0
.balign 0x80
    rockchip_hal_fatal 1
.balign 0x80
    rockchip_hal_fiq_entry
.balign 0x80
    rockchip_hal_fatal 3
// Current EL with SP_ELx.
.balign 0x80
    rockchip_hal_fatal 0
.balign 0x80
    rockchip_hal_fatal 1
.balign 0x80
    rockchip_hal_fiq_entry
.balign 0x80
    rockchip_hal_fatal 3
// Lower EL, AArch64 and AArch32: not used.
.rept 8
.balign 0x80
    rockchip_hal_fatal 4
.endr
"#
);

/// Called by the vector table for an exception other than an FIQ: a
/// synchronous exception (0), IRQ (1), `SError` (3) or one from a lower level
/// (4), with its syndrome, return and fault addresses. Panics with them.
#[unsafe(no_mangle)]
extern "C" fn __rockchip_hal_exception(kind: u64, esr: u64, elr: u64, far: u64) -> ! {
    let name = match kind {
        0 => "synchronous exception",
        1 => "IRQ",
        3 => "SError",
        _ => "exception from a lower level",
    };
    panic!("{name}: ESR {esr:#x}, ELR {elr:#x}, FAR {far:#x}");
}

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
