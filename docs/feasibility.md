# Feasibility: bare-metal Rust on the Radxa ZERO 3W (RK3566 + AIC8800D80)

Date: 2026-12-04. Desk research only; no board work yet.

## Verdict

**Conditional go, behind a cheap kill gate.** The radio is much less of a blocker than the brief assumed, because an OS-independent, Apache-2.0 Rust driver for the AIC8800 already exists (`aic8800` on crates.io). That crate has never been validated on a D80, though, and has no WPA2 access point. The AIC8800 firmware also has no redistribution license, which matters for a shipped product.

The full port is about **45-80 focused days**, against about 4 days for rpi-hal, where `cyw43` and `embassy-usb-synopsys-otg` already existed. USB (DWC3, about 11-18 days) is now as large a risk as the radio.

Recommended plan: spend 2-3 weeks on the gate below. If it passes, continue. If it fails, stop, and run Linux on this board or stay on the Pi.

**Gate:** MaskROM-loaded image, UART log, DWMMC SDIO host, the `aic8800` crate loading D80 firmware and raising an _open_ access point that a phone can see. This gate drives the D80 path, the SDIO host and the boot loop end to end, all on real hardware.

## Which radio

The current AliExpress listing (Radxa's own store, 1 GB / no eMMC variant) says "WiFi 6 & BT 5.4", which is the Radxa Wireless Module D8 (AIC8800D80), not the early AP6212. Confirm against the module's markings when the board is at hand.

## AIC8800D80

### Linux driver (github.com/radxa-pkg/aic8800)

- **Size:** about 94k lines of C for SDIO: `aic8800_bsp` 26.5k (bus, firmware load, of which 16k is a firmware C array), `aic8800_fdrv` 64.8k (cfg80211 FullMAC), `aic8800_btlpm` 2.5k (BT low-power helper).
- **Origin:** RivieraWaves (CEVA) `rwnx` FullMAC, "Copyright (C) RivieraWaves", `MODULE_LICENSE("GPL")`. Our crates are MIT OR Apache-2.0, so we cannot translate this code; use it only as a protocol reference.
- **Upstream:** an RFC to upstream it (July 2026, about 67k lines) is the same vendor code tidied up. It has not been run on hardware, and an earlier version was told to redesign from scratch. It is not a cleaner reference.
- **Documentation:** no programming guide. The only datasheet is a preliminary, confidential-marked "AIC8800D80 DataSheet v0.1" (pins, electrical) on dl.radxa.com.

### Host-to-chip protocol

- **SDIO:** vendor/device 0xc8a1/0x0082, one function, 512-byte blocks. Control is a handful of CMD52 registers (interrupt enable/pending, flow control, byte-mode length; the D80 uses the "V3" register map). Data goes through two CMD53 FIFO addresses. This is far simpler than the Broadcom backplane on the Pi.
- **Frame types:** a frame header carries a type: data (0x00), config/command (0x10), command response (0x11), data confirm (0x12) and firmware print (0x13). Commands are RivieraWaves LMAC messages (`MM_*`, `ME_*`, `APM_*`) with a message ID, destination task and parameter struct.
- **Firmware load:** the ROM accepts `DBG_MEM_BLOCK_WRITE` and `DBG_START_APP` messages. The host writes the patch table, the patches and the FullMAC firmware (`fmacfw_8800d80_u02.bin`, about 340 KB) into chip RAM, then starts it. The firmware is Thumb code for an on-chip Cortex-M.
- **Wi-Fi and Bluetooth sharing:** the same firmware serves both. Bluetooth HCI over SDIO exists (`aic_btsdio.c`) but is compiled out by default (`CONFIG_SDIO_BT=n`). On the ZERO 3W, Bluetooth is **H4 over UART1 at 1.5 Mbaud with RTS/CTS**. Radxa's `rsetup` runs `hciattach` on ttyS1, and the mainline device tree enables `uart1m0` with `uart-has-rtscts`. The BT patches still arrive over SDIO during the BSP's start-up. That suits zompinc/bt-classic, and rpi-hal's `bluetooth.rs` already does H4 over a UART.
- **Board wiring (mainline `rk3566-radxa-zero-3w.dts`):**
  - Wi-Fi is on `sdmmc1`: 4-bit, SDR104, reset on GPIO0_C0, 32 kHz clock from the RK817 PMIC.
  - Bluetooth: `bt_reg_on` GPIO0_C1, `bt_wake_host` GPIO0_B3, `host_wake_bt` GPIO0_B4.

### AP mode and WPA2

The firmware does **not** run the WPA2 authenticator. The Linux driver registers `start_ap`, `add_key` and `WIPHY_FLAG_CONTROL_PORT_PROTOCOL` but no 4-way-handshake offload, so hostapd does the handshake on the host. This is the same situation as the Pi. embassy's `cyw43/src/host_auth.rs` (716 lines, WPA2-PSK/CCMP) does no I/O itself, so it can be lifted into a shared crate and fed EAPOL frames and key installs from the AIC8800 driver instead.

### Existing Rust code

- **`aic8800` 0.3.3 on crates.io** ([rcore-os/tgoskits, drivers/net/aic8800](https://github.com/rcore-os/tgoskits/tree/main/drivers/net/aic8800)):
  - Apache-2.0, about 14.8k lines, actively released.
  - Built as a poll-driven state machine with no threads, IRQs or sleeps, on `sdmmc-protocol` for SDIO. That fits embassy.
  - Has a D80 chip profile and start-up path, a TX/RX data plane with credit flow control, a WPA2 _supplicant_ (station side) and host tests.
  - Missing: AP mode is open only (`StartOpenAccessPoint`), and its validation board is an AIC8800DC, not a D80. Its build script downloads firmware from a third-party GitHub repo (pinned SHA-256).
  - **This is the main reason the radio is now feasible.**
- **Ticonderoga2017/aic8800_fw:** about 1.2k lines, firmware upload only. Its D80 path has its patch and system config left as TODO, and it commits unlicensed blobs. Useful only as a cross-check.
- **Elsewhere:** RT-Smart (Kendryte K230 SDK) has an AIC8800 option; I did not inspect it. No Zephyr or NuttX port was found.

### Firmware license

No document grants redistribution:

- Radxa's `debian/copyright` labels all of `src/` GPL-2, including the blobs, with no firmware clause.
- armbian/firmware's `aic8800/` has no notice.
- There is no linux-firmware WHENCE entry, and the upstream RFC says redistribution permission "not yet available".

For an open-source crate, load the firmware from a user-supplied file and do not vendor it. For a shipped dongle, the firmware on its SD card needs a license from Aicsemi or Radxa, the same way Radxa ships it in its own images. Ask Radxa.

### Compared with the UWE5622 (Orange Pi)

sunxi-hal has no UWE5622 report yet, so there is nothing to compare against. The useful difference to pass on: the AIC8800 already has an OS-independent Rust driver; as far as I know the UWE5622 has none.

## USB device (DWC3)

The RK3566 OTG port is a DWC3 at 0xfcc00000, USB 2.0 high speed only, with an INNO USB2 PHY at 0xfe8a0000 (GRF 0xfdca0000).

- **Rust:** no crate on crates.io and no embassy driver. [ferrix-os/ferrix](https://github.com/ferrix-os/ferrix/tree/master/src/lib/drivers/usb/dwc3) (MIT) has a device-mode DWC3 driver that enumerates a Pixel 7 at high speed and echoes CDC-ACM data. It is the best Rust code to read.
- **C reference:** Xilinx's bare-metal `usbpsu` (MIT, about 6.4k lines with headers, cache-aware) is the closest C model. U-Boot's dwc3 (GPL) and `phy-rockchip-inno-usb2.c` show the Rockchip glue.
- **Work involved:** event buffer, endpoint commands, TRB rings, the EP0 three-stage state machine, and mapping all of it onto embassy-usb's async endpoints. Non-coherent DMA on the Cortex-A55 means cleaning and invalidating caches, or a non-cacheable DMA region.
- **Before taking over the controller:** reset it through the CRU, because the boot ROM can leave it running after a MaskROM boot.
- **Estimate:** 11-18 days, as follows:
  - 4-7 days to enumeration
  - 4-6 days for EP0 and bulk under embassy-usb, including the AOA re-enumeration
  - 3-5 days for robustness: bus reset, replug, suspend
- **Main risk:** thinly documented GRF settings that force device mode (VBUS/ID override). Mitigation: dump the registers a working Linux or U-Boot gadget leaves, and diff against ours.

## Estimate

Focused days, assuming the bench is free (UART adapter, USB-C cable, SD reader).

| Piece                                                                      | Days      | Notes                                                                                 |
| -------------------------------------------------------------------------- | --------- | ------------------------------------------------------------------------------------- |
| MaskROM host tool (`nusb`, like sunxi-run) + DDR blob + UART hello         | 3-5       | rkbin RK3566 DDR blob; WinUSB via Zadig                                               |
| MMU/caches, GICv3, generic timer, embassy executor                         | 3-5       | Much carries over from rpi-hal and sunxi-hal                                          |
| Clocks (CRU), pinmux, GPIO, RK817 PMIC over I2C                            | 3-6       | The PMIC may need programming for the module's 32 kHz clock and supply: open question |
| DWMMC host: SD card (sdmmc0) and SDIO (sdmmc1)                             | 5-8       | Pi's `sdstore.rs` reused on top                                                       |
| AIC8800: port the `aic8800` crate to embassy and our SDIO host             | 3-5       |                                                                                       |
| AIC8800: D80 validation, patches and system config                         | 3-10      | Widest range; the crate has never run on a D80                                        |
| AIC8800: WPA2 access point (key install, control port, shared `host_auth`) | 4-7       |                                                                                       |
| embassy-net driver glue, DHCP server, TCP to port 5288                     | 2-3       |                                                                                       |
| Bluetooth: BT patch load over SDIO, H4 on UART1 at 1.5 Mbaud               | 3-6       | Vendor BT reports under Linux are mixed                                               |
| DWC3 device driver + embassy-usb                                           | 11-18     |                                                                                       |
| Port `firmware/rpi-zero2w` onto the new HAL, end-to-end test in the car    | 4-7       |                                                                                       |
| **Total**                                                                  | **44-80** | Roughly 2-4 months of focused work                                                    |

## Risks, highest first

1. **AIC8800D80 path never validated in Rust.** The patch tables, system config and calibration may need careful work from the GPL driver as a reference, without copying it.
1. **Firmware redistribution.** No license exists today; a product needs one.
1. **DWC3 device mode.** Large, with undocumented Rockchip glue and cache-coherency bugs that are hard to see without a USB analyzer.
1. **Bluetooth Classic quality on the AIC8800.** Armbian forum reports of BT failures under Linux; verify RFCOMM pairing with a phone early.
1. **Rockchip power-up details.** The RK817 PMIC (32 kHz clock, regulators), DDR blob, and closed boot pieces.

## Alternatives

- Run Linux (Radxa's image) on the ZERO 3W for the dongle. All the drivers exist, at the cost of boot time and a bigger image.
- Stay on the Pi Zero 2 W, where rpi-hal is done.
- An external radio, for example the ESP32 Bluetooth path that aa-dongle already has (`firmware/esp32-bt`). The Wi-Fi side would still need another chip.

## Sources

- Radxa driver package: https://github.com/radxa-pkg/aic8800 (read locally)
- `aic8800` crate: https://crates.io/crates/aic8800, https://github.com/rcore-os/tgoskits/tree/main/drivers/net/aic8800
- aic8800_fw: https://github.com/Ticonderoga2017/aic8800_fw
- Upstream RFC: https://lwn.net/Articles/1083998/, https://lwn.net/Articles/1084468/; earlier review: https://lists.openwall.net/netdev/2025/10/21/79
- Firmware license status: https://lists.openwall.net/netdev/2025/12/03/44, https://github.com/radxa-pkg/aic8800/blob/main/debian/copyright
- Datasheet: https://dl.radxa.com/zero3/docs/hw/3w/AIC8800D80_DataSheet_v0.1.pdf
- Radxa BT setup: https://github.com/radxa-pkg/rsetup
- Board listing: https://www.aliexpress.com/item/1005007614734251.html
- DWC3: https://github.com/ferrix-os/ferrix, https://github.com/Xilinx/embeddedsw/tree/master/XilinxProcessorIPLib/drivers/usbpsu/src, https://github.com/u-boot/u-boot/tree/master/drivers/usb/dwc3
- MaskROM leaves USB running: https://lists.denx.de/pipermail/u-boot/2026-April/616226.html
