/* Linker script for the resident loader (dram-loader, src/loader.rs): the
 * top 16 MiB of DRAM, from 0x3F000000, its stack at the end of DRAM.
 * rockchip-run sends it through dram-linux-boot, which copies it there and
 * jumps to _start; a reset of core 0 comes back to _start through the
 * trampoline in the PMU SRAM. */

ENTRY(_start)

PROVIDE(__load_address = 0x3F000000);

__stack_top = 0x40000000;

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

ASSERT(__bss_end <= __stack_top - 0x100000, "the loader and 1 MiB of stack do not fit in the top 16 MiB of DRAM");
