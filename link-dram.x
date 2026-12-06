/* Linker script for a program in DRAM, loaded over USB in MaskROM mode.
 *
 * rockchip-run first sends Rockchip's DDR init blob, which the boot ROM runs
 * from the system SRAM and which returns once DRAM works. It then sends the
 * program with request code 0x472, which the boot ROM loads at the start of
 * DRAM, where U-Boot links its RK3568 SPL, and calls in AArch64. As in the
 * SRAM, `_start` may be entered at its first word or the next.
 *
 * The ZERO 3W has 1 GiB of DRAM from address 0. The program keeps to the
 * first 64 MiB for now, its stack at the top of them. */

ENTRY(_start)

PROVIDE(__load_address = 0x00000000);

__stack_top = 0x04000000;

/* One segment, without the ELF headers, as in link.x. */
PHDRS
{
  image PT_LOAD;
}

SECTIONS
{
  . = __load_address;

  .text : {
    KEEP(*(.text._start))
    *(.text .text.*)
  } :image

  .rodata : ALIGN(8) {
    *(.rodata .rodata.*)
  } :image

  .data : ALIGN(8) {
    *(.data .data.*)
  } :image

  .bss (NOLOAD) : ALIGN(16) {
    __bss_start = .;
    *(.bss .bss.*)
    *(COMMON)
    . = ALIGN(16);
    __bss_end = .;
  } :image

  /DISCARD/ : {
    *(.comment)
    *(.ARM.exidx .ARM.exidx.*)
  }
}

ASSERT(__bss_end <= __stack_top - 0x100000, "program and 1 MiB of stack do not fit in the first 64 MiB of DRAM");
