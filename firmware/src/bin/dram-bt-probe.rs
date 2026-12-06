//! Bluetooth step 1: boots the AIC8800D80 (Bluetooth patches and Wi-Fi
//! firmware, as dram-aic-boot), then talks HCI to its Bluetooth controller
//! over UART1 at 1.5 Mbaud with H4 framing: Reset, Read Local Version, Read
//! `BD_ADDR`, then a 5 s inquiry that lists the devices it hears. Ends with
//! `bt-probe: done` or `bt-probe: failed`.
//!
//! Needs the firmware files: `sh scripts/fetch-aic-firmware.sh`, then
//! `cargo run --release --features aic-firmware --bin dram-bt-probe`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800,
        boot::{self, Firmware},
    },
    gpio::Pin,
    grf,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart1, Uart2},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);
/// `BT_REG_ON`, its Bluetooth enable: `GPIO0_C1`, high for on.
const BT_REG_ON: Pin = Pin::new(0, 17);

/// The HCI rate the Bluetooth patch table configures (`BTMODE_VALUES`).
const HCI_BAUD: u32 = 1_500_000;
/// How long to wait for a command's reply. Some controllers take over a
/// second for some commands.
const COMMAND_TIMEOUT_US: u64 = 5_000_000;

macro_rules! fw {
    ($name:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../aic-fw/", $name))
    };
}

const FIRMWARE: Firmware<'static> = Firmware {
    table: fw!("fw_patch_table_8800d80_u02.bin"),
    adid: fw!("fw_adid_8800d80_u02.bin"),
    patch: fw!("fw_patch_8800d80_u02.bin"),
    ext: &[fw!("fw_patch_8800d80_u02_ext0.bin")],
    wifi: fw!("fmacfw_8800d80_u02.bin"),
};

fn main() -> ! {
    timer::init();
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} bt-probe", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on, Bluetooth enabled with it.
    grf::wifi_reg_on();
    grf::bt_reg_on();
    WL_REG_ON.set_output(false);
    BT_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    BT_REG_ON.set_output(true);
    timer::delay_us(100_000);

    let mut host = Host::sdmmc1();
    let ok = match boot_module(&mut host, &mut uart) {
        Ok(()) => {
            let mut hci = Hci {
                uart: Uart1::new(HCI_BAUD),
                buf: [0; 260],
            };
            match probe(&mut hci, &mut uart) {
                Ok(()) => true,
                Err(e) => {
                    writeln!(uart, "HCI: {e:?}").ok();
                    false
                }
            }
        }
        Err(e) => {
            writeln!(uart, "boot: {e:?}").ok();
            false
        }
    };
    writeln!(uart, "bt-probe: {}", if ok { "done" } else { "failed" }).ok();
    loop {
        core::hint::spin_loop();
    }
}

fn boot_module(host: &mut Host, uart: &mut Uart2) -> Result<(), boot::BootError> {
    let chip = |name| move |e| boot::BootError::Chip(name, e);
    host.init()
        .map_err(|e| boot::BootError::Chip("host init", aic8800::Error::Sdio(e.into())))?;
    let card = Card::init(host).map_err(|e| chip("card init")(e.into()))?;
    #[expect(
        clippy::large_stack_arrays,
        reason = "programs in DRAM have a 1 MiB stack (link-dram.x)"
    )]
    let mut rx = [0; 0x70 * 512];
    let mut aic = Aic8800::new(card, &mut rx).map_err(chip("function 1 setup"))?;
    let start = timer::now_us();
    let status = boot::boot(&mut aic, &FIRMWARE, |_, _| {})?;
    writeln!(
        uart,
        "module booted in {} ms; status {status:#010x}",
        (timer::now_us() - start) / 1000
    )
    .ok();
    Ok(())
}

#[derive(Debug)]
#[expect(dead_code, reason = "the fields are printed through Debug")]
enum HciError {
    /// No complete event within the time limit; the bytes received so far.
    Timeout(usize),
    /// A packet that is not an event (H4 type byte).
    NotEvent(u8),
    /// The UART lost or garbled a byte.
    Line(u8),
    /// A command failed: opcode and status.
    Status(u16, u8),
}

/// H4 over UART1: commands out, events in.
struct Hci {
    uart: Uart1,
    /// The last event: code, length, parameters.
    buf: [u8; 260],
}

impl Hci {
    fn command(&mut self, opcode: u16, params: &[u8]) {
        let [lo, hi] = opcode.to_le_bytes();
        #[expect(clippy::cast_possible_truncation, reason = "params are short")]
        self.uart.write_all(&[1, lo, hi, params.len() as u8]);
        self.uart.write_all(params);
    }

    /// Waits for the next event and returns its code and parameters.
    fn event(&mut self, timeout_us: u64) -> Result<(u8, &[u8]), HciError> {
        let deadline = timer::now_us() + timeout_us;
        let mut n = 0;
        // Type byte, then code and length, then the parameters.
        loop {
            let byte = loop {
                match self.uart.read_byte() {
                    Ok(Some(b)) => break b,
                    Ok(None) if timer::now_us() > deadline => {
                        return Err(HciError::Timeout(n));
                    }
                    Ok(None) => {}
                    Err(e) => return Err(HciError::Line(e.0)),
                }
            };
            if n == 0 {
                if byte != 4 {
                    return Err(HciError::NotEvent(byte));
                }
                n = 1;
                continue;
            }
            self.buf[n - 1] = byte;
            n += 1;
            if n >= 3 && n - 3 == usize::from(self.buf[1]) {
                return Ok((self.buf[0], &self.buf[2..n - 1]));
            }
        }
    }

    /// Sends a command and returns its Command Complete return parameters
    /// after the status, which must be 0.
    fn call(&mut self, opcode: u16, params: &[u8]) -> Result<&[u8], HciError> {
        self.command(opcode, params);
        loop {
            let (code, p) = self.event(COMMAND_TIMEOUT_US)?;
            // Command Complete: credits, opcode, status, results.
            if code == 0x0E && p.len() >= 4 && u16::from_le_bytes([p[1], p[2]]) == opcode {
                if p[3] != 0 {
                    return Err(HciError::Status(opcode, p[3]));
                }
                let len = p.len();
                return Ok(&self.buf[2 + 4..2 + len]);
            }
        }
    }
}

const RESET: u16 = 0x0C03;
const WRITE_INQUIRY_MODE: u16 = 0x0C45;
const READ_LOCAL_VERSION: u16 = 0x1001;
const READ_BD_ADDR: u16 = 0x1009;
const INQUIRY: u16 = 0x0401;

fn probe(hci: &mut Hci, uart: &mut Uart2) -> Result<(), HciError> {
    // Anything the controller sent on its own after starting.
    let mut stray = 0;
    let until = timer::now_us() + 100_000;
    while timer::now_us() < until {
        if let Ok(Some(b)) = hci.uart.read_byte() {
            if stray < 32 {
                write!(uart, "{b:02x} ").ok();
            }
            stray += 1;
        }
    }
    writeln!(uart, "{stray} bytes before Reset").ok();

    hci.call(RESET, &[])?;
    writeln!(uart, "Reset: ok").ok();

    let v = hci.call(READ_LOCAL_VERSION, &[])?;
    if v.len() >= 8 {
        writeln!(
            uart,
            "version: HCI {} rev {:#06x}, LMP {} subversion {:#06x}, manufacturer {:#06x}",
            v[0],
            u16::from_le_bytes([v[1], v[2]]),
            v[3],
            u16::from_le_bytes([v[6], v[7]]),
            u16::from_le_bytes([v[4], v[5]]),
        )
        .ok();
    }

    let a = hci.call(READ_BD_ADDR, &[])?;
    if a.len() >= 6 {
        writeln!(
            uart,
            "BD_ADDR: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            a[5], a[4], a[3], a[2], a[1], a[0]
        )
        .ok();
    }

    // Results with RSSI.
    hci.call(WRITE_INQUIRY_MODE, &[1])?;
    // General inquiry access code, 4 * 1.28 s, no limit on responses.
    hci.command(INQUIRY, &[0x33, 0x8B, 0x9E, 4, 0]);
    let mut found = 0;
    loop {
        let (code, p) = hci.event(10_000_000)?;
        match code {
            // Command Status for the inquiry.
            0x0F if p.len() >= 4 => {
                if p[0] != 0 {
                    return Err(HciError::Status(INQUIRY, p[0]));
                }
                writeln!(uart, "inquiry started").ok();
            }
            // Inquiry Result (standard, with RSSI, extended): address first.
            0x02 | 0x22 | 0x2F if p.len() >= 7 => {
                found += 1;
                let rssi = match code {
                    0x22 | 0x2F if p.len() >= 15 => Some(p[14].cast_signed()),
                    _ => None,
                };
                write!(
                    uart,
                    "  {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    p[6], p[5], p[4], p[3], p[2], p[1]
                )
                .ok();
                if let Some(r) = rssi {
                    write!(uart, " rssi {r} dBm").ok();
                }
                writeln!(uart).ok();
            }
            // Inquiry Complete.
            0x01 => {
                writeln!(
                    uart,
                    "inquiry complete, status {:#04x}, {found} result(s)",
                    p.first().copied().unwrap_or(0xFF)
                )
                .ok();
                return Ok(());
            }
            _ => {
                writeln!(uart, "event {code:#04x}, {} bytes", p.len()).ok();
            }
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    loop {
        core::hint::spin_loop();
    }
}
