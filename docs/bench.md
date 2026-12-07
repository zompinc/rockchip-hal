# Bench

How this board is wired to the PC and how to reset it. The conventions for sharing a PC with other boards' sessions are in the `zomp-bench` skill.

## Connections

| What                           | PC side                                                                                      | Board side                                                    |
| ------------------------------ | -------------------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| Boot ROM (MaskROM)             | USB `2207:350a`, WinUSB driver                                                               | the OTG USB-C port                                            |
| Console, UART2 at 115,200 baud | a 3.3 V USB serial adapter (a CP2102 here); name its port with `ROCKCHIP_PORT` (`COM3` here) | header pins 8 (board TX), 10 (board RX), 6 (GND); no 5 V wire |

Rockchip's `Rockusb` driver package, if installed, binds to the board in place of WinUSB on every new port; remove it with `pnputil /delete-driver`.

## Resetting

Programs that end or panic go back to the resident loader ([loader.md](loader.md)), so only the first run after a power-up needs the boot ROM, and with it a hibernate. A program that hangs, resets the chip or boots Linux still needs one.

Of the methods in `zomp-bench`, only the last works for this board today (details in [manual-tests.md](manual-tests.md)):

1. In software (`cru::reset`, an RK817 restart): the boot ROM comes back on USB, but hangs.
1. Replugging the board, any port or hub: the boot ROM hangs during Windows' enumeration. Replugging the console adapter with it, so nothing powers the board for 10 s, does not help either: twice on 2026-12-07, after a Linux boot, the boot ROM came back on USB unable to run code. So the console adapter does not keep the board half powered, and a switched hub port cutting power alone is unlikely to do better than a replug. The two replugs did clear whatever Linux leaves behind: the hibernate after them worked the first time.
1. Port power or the board's power alone: not tried yet.
1. **Hibernating the PC works,** with the board on the port it was enumerated on first. The PC must wake itself: [`scripts/cycle-run.sh`](../scripts/cycle-run.sh) asks an always-on machine (`WAKE_HOST`) to send Wake-on-LAN, hibernates, waits for the wake, then runs one program. It follows the bench files in `zomp-bench` before hibernating.

```sh
WAKE_HOST=root@router ROCKCHIP_PORT=COM3 scripts/cycle-run.sh run.log \
  --bin irq-tick -- --until "irq-tick: done|irq-tick: failed" --timeout 30
```

The board is back when `rockchip-run` prints `sent ... bytes` and the program's banner follows. A plain `cargo run` (`rockchip-run`) then installs the loader on its own when `dram-loader` is built (`cargo build --release --features usb --bins`).

Once Linux has run on the board (`rockchip-run --linux`), the next hibernate leaves the boot ROM unable to run code, even after Linux powered off, and the one after that brings it back: 4 of 4 times on 2026-12-07, against 12 of 12 hibernates working before Linux first ran. The cause is not known; something Linux sets, perhaps in the RK817, outlasts one power cut. `cycle-run.sh` hibernates a second time when the boot ROM is not ready.
