/* Linker script for a program in the RK3566's system SRAM, loaded over USB in
 * MaskROM mode.
 *
 * The system SRAM runs from 0xfdcc0000 to 0xfdcd0000 (64 KiB). The boot ROM
 * keeps its stack in 0xfdcc0600-0xfdcc1000 and loads what it receives with
 * request code 0x471 (normally Rockchip's DDR init blob) at 0xfdcc1000, the
 * address U-Boot links its RK3568 TPL at, then calls the word after it in
 * AArch64 (the first is the slot for a boot image's RK33 magic). A program
 * that never returns to the boot ROM can use the rest of the SRAM, so its
 * stack starts at the top. */

ENTRY(_start)

PROVIDE(__load_address = 0xfdcc1000);

__stack_top = 0xfdcd0000;

/* One segment, without the ELF headers: by default the linker maps them into
 * a segment of their own just below the program, which would land in the
 * boot ROM's stack. */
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

ASSERT(__bss_end <= __stack_top - 0x2000, "program and 8 KiB of stack do not fit in the system SRAM");
