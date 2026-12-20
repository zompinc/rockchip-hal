//! Cargo runner for rockchip-hal programs: loads the ELF cargo built over USB
//! through the boot ROM's MaskROM mode, which calls it, then shows the console
//! with timestamps.
//!
//! ```text
//! rockchip-run <elf> [--port PORT] [--until TEXT[|TEXT...]] [--timeout SECONDS]
//!                    [--ddr BLOB] [--linux DIR [--bl31 ELF]] [--no-loader]
//!                    [--input FILE --input-after TEXT]
//! rockchip-run <elf> --slot [--until ...] [--timeout ...]
//! rockchip-run <dram-loader> --sd-boot [--ddr BLOB]
//! rockchip-run <elf> --sd-image FILE [--ddr BLOB]
//! rockchip-run <elf> --update FILE
//! rockchip-run --public-key
//! rockchip-run --version
//! ```
//!
//! A program linked at the system SRAM (`link.x`) goes there directly. One
//! linked at the start of DRAM (`link-dram.x`) goes after Rockchip's DDR init
//! blob, which the boot ROM runs first to set up DRAM: from `--ddr`, else
//! `ROCKCHIP_DDR_BLOB`, else `rkbin/rk3566_ddr_1056MHz_v1.26.bin`, where
//! `scripts/fetch-rkbin.sh` puts it.
//!
//! The board must be in MaskROM mode: with no SD card in the Radxa ZERO 3W
//! (which has no eMMC) the boot ROM finds nothing to boot and goes there. The
//! runner first checks that the boot ROM is ready, by having it run a program
//! that only returns: being on USB proves nothing, since it stays there while
//! a program runs. If it is not ready, the runner runs the command in
//! `ROCKCHIP_POWER_CYCLE`, if set, to cut the board's power. Resetting the
//! chip from software does not help: the boot ROM comes back on USB but runs
//! nothing (`docs/manual-tests.md`).
//!
//! The resident loader (`dram-loader`, `docs/loader.md`) spares the boot
//! ROM: if its USB serial port is present, the runner sends the program
//! through it. If not, and the boot ROM is ready, the runner installs it
//! first, when `dram-loader` and `dram-linux-boot` are built beside the
//! program (`cargo build --release --features usb --bins`), and goes on
//! through it; otherwise, or with `--no-loader`, the boot ROM runs the
//! program as before. A program goes back to the loader by calling
//! `loader::exit`.
//!
//! With `--linux`, the program must be `dram-linux-boot`, which boots Linux from
//! the files ramroot makes in `DIR`, with Rockchip's BL31 from `--bl31`, else
//! `rkbin/rk3568_bl31_v1.46.elf` (see `linux.rs`).
//!
//! With `--input`, the runner types the file's lines into the console, a
//! line every two seconds, once a console line contains `--input-after`:
//! for commands to a shell on the board.
//!
//! With `--sd-image`, the runner loads nothing: it writes a card image to
//! `FILE` from which the boot ROM boots the program on its own, after the
//! DDR blob (`sdimage.rs`). The program must run in DRAM; `dram-loader`
//! goes behind the stub that installs it, so the card boots the resident
//! loader.
//!
//! With `--update`, the runner loads nothing: it writes a signed update
//! (ab-boot's `update`) of the program's slot image, which the program
//! installs from the card. The program names its product and version in the
//! symbols `UPDATE_PRODUCT` and `UPDATE_VERSION`. The signing key is
//! `UPDATE_SIGNING_KEY`: 32 bytes in hex. `--public-key` prints the key's
//! public half, to build into the program.
//!
//! With `--slot`, the runner sends the program through the loader as a slot
//! image (`ab-boot`) to the SD card's spare slot, then has the loader boot
//! it, on trial until it confirms itself (`rockchip_hal::slots`). With
//! `--sd-boot`, it writes the card's boot area (the DDR blob and the given
//! loader, as `--sd-image` lays them out) through `dram-sd-boot`, built
//! beside it: an update of the card's loader without a card reader. Both
//! need the loader on USB.
//!
//! The console port comes from `--port`, else `ROCKCHIP_PORT`, else the only
//! USB serial port present. Without `--until` the console runs until Ctrl-C;
//! with it, the runner exits 0 on the first line containing one of the texts
//! and 1 if `--timeout` (default 30 s) passes first.

mod fdt;
mod hand_back;
mod linux;
mod loader;
mod maskrom;
mod sdimage;
mod slots;

use object::{Object, ObjectSegment};
use std::{
    env,
    path::Path,
    process::{Command, ExitCode},
    time::{Duration, Instant},
};

/// The console rate.
const BAUD: u32 = 115_200;
/// How long the board takes from a power cycle to MaskROM showing up on USB.
const POWER_CYCLE_WAIT: Duration = Duration::from_secs(20);
/// Where the boot ROM loads first-stage code: the system SRAM above its own
/// stack. Programs must start there; the top 8 KiB is left for their stack
/// (see link.x).
const SRAM_LOAD: u64 = 0xFDCC_1000;
const SRAM_END: u64 = 0xFDCD_0000 - 0x2000;
/// Where the boot ROM loads code for DRAM, and the end of what link-dram.x
/// lets a program use below its 1 MiB stack.
const DRAM_LOAD: u64 = 0;
const DRAM_END: u64 = 0x0400_0000 - 0x10_0000;
/// The pause between lines of `--input`.
const INPUT_GAP: Duration = Duration::from_secs(2);
/// How long the loader may take to be back on USB after a program ends.
const LOADER_RETURN: Duration = Duration::from_secs(3);
/// How long the loader takes to come up on USB once installed.
const LOADER_WAIT: Duration = Duration::from_secs(15);
/// The DDR blob's default path, relative to the repository root.
const DEFAULT_DDR_BLOB: &str = "rkbin/rk3566_ddr_1056MHz_v1.26.bin";
/// BL31's default path, relative to the repository root.
const DEFAULT_BL31: &str = "rkbin/rk3568_bl31_v1.46.elf";

/// Where a program runs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Sram,
    Dram,
}

type Result<T> = std::result::Result<T, String>;

struct Args {
    elf: String,
    port: Option<String>,
    until: Vec<String>,
    timeout: Duration,
    ddr: Option<String>,
    linux: Option<String>,
    bl31: Option<String>,
    input: Option<Input>,
    no_loader: bool,
    sd_image: Option<String>,
    slot: bool,
    sd_boot: bool,
    update: Option<String>,
}

/// Lines to type into the console, once a line contains `after`.
struct Input {
    after: String,
    lines: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let mut args = env::args().skip(1);
    let mut elf = None;
    let mut port = None;
    let mut until = Vec::new();
    let mut timeout = Duration::from_secs(30);
    let mut ddr = None;
    let mut linux = None;
    let mut bl31 = None;
    let mut input = None;
    let mut input_after = None;
    let mut no_loader = false;
    let mut sd_image = None;
    let mut slot = false;
    let mut sd_boot = false;
    let mut update = None;
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--version" => {
                println!("rockchip-run {}", env!("ROCKCHIP_RUN_VERSION"));
                std::process::exit(0);
            }
            "--port" => port = Some(value("--port")?),
            "--no-loader" => no_loader = true,
            "--ddr" => ddr = Some(value("--ddr")?),
            "--sd-image" => sd_image = Some(value("--sd-image")?),
            "--slot" => slot = true,
            "--sd-boot" => sd_boot = true,
            "--update" => update = Some(value("--update")?),
            "--public-key" => {
                println!("{}", hex(&ab_boot::update::public_key(&signing_key()?)));
                std::process::exit(0);
            }
            "--linux" => linux = Some(value("--linux")?),
            "--bl31" => bl31 = Some(value("--bl31")?),
            "--input" => input = Some(value("--input")?),
            "--input-after" => input_after = Some(value("--input-after")?),
            "--until" => until = value("--until")?.split('|').map(String::from).collect(),
            "--timeout" => {
                let s = value("--timeout")?;
                let secs: f64 = s.parse().map_err(|_| format!("bad --timeout {s}"))?;
                timeout = Duration::from_secs_f64(secs);
            }
            _ if arg.starts_with("--") => return Err(format!("unknown option {arg}")),
            _ if elf.is_none() => elf = Some(arg),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    Ok(Args {
        elf: elf.ok_or("usage: rockchip-run <elf> [--port PORT] [--until TEXT] [--timeout S]")?,
        port,
        until,
        timeout,
        ddr,
        linux,
        bl31,
        input: match (input, input_after) {
            (Some(path), Some(after)) => Some(Input {
                after,
                lines: std::fs::read_to_string(&path)
                    .map_err(|e| format!("{path}: {e}"))?
                    .lines()
                    .map(String::from)
                    .collect(),
            }),
            (None, None) => None,
            _ => return Err("--input and --input-after go together".into()),
        },
        no_loader,
        sd_image,
        slot,
        sd_boot,
        update,
    })
}

/// A program's loadable segments laid out from its first address, as
/// `objcopy -O binary` makes them, where it runs, and how many bytes it
/// takes in memory, `.bss` included.
fn load_elf(path: &str) -> Result<(Place, Vec<u8>, u64)> {
    let (base, image, mem_size, entry) = read_elf(path)?;
    let end = base + image.len() as u64;
    // The boot ROM picks the address and jumps to the start, so the program
    // must start exactly there.
    let place = match base {
        SRAM_LOAD if end <= SRAM_END => Place::Sram,
        DRAM_LOAD if end <= DRAM_END => Place::Dram,
        _ => {
            return Err(format!(
                "{path}: occupies {base:#x}..{end:#x}; it must start at {SRAM_LOAD:#x} and \
                 end by {SRAM_END:#x} (link.x), or start at {DRAM_LOAD:#x} and end by \
                 {DRAM_END:#x} (link-dram.x)"
            ));
        }
    };
    if entry != base {
        return Err(format!("{path}: entry {entry:#x}, not its start {base:#x}"));
    }
    Ok((place, image, mem_size))
}

/// A program's image from its first address, as `objcopy -O binary` makes
/// it; that address; the bytes it takes in memory, `.bss` included; and its
/// entry.
fn read_elf(path: &str) -> Result<(u64, Vec<u8>, u64, u64)> {
    let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let file = object::File::parse(&*data).map_err(|e| format!("{path}: {e}"))?;
    let mem_end = file
        .segments()
        .map(|s| s.address() + s.size())
        .max()
        .unwrap_or(0);
    let segments: Vec<_> = file
        .segments()
        .filter_map(|s| {
            let bytes = s.data().ok()?;
            (!bytes.is_empty()).then_some((s.address(), bytes))
        })
        .collect();
    let base = segments
        .iter()
        .map(|s| s.0)
        .min()
        .ok_or("no loadable segments")?;
    let end = segments
        .iter()
        .map(|(a, b)| a + b.len() as u64)
        .max()
        .unwrap_or(base);
    let too_big = |_| format!("{path}: image too large");
    let mut image = vec![0u8; usize::try_from(end - base).map_err(too_big)?];
    for (addr, bytes) in segments {
        let off = usize::try_from(addr - base).map_err(too_big)?;
        image[off..off + bytes.len()].copy_from_slice(bytes);
    }
    Ok((base, image, mem_end - base, file.entry()))
}

fn pick_port(explicit: Option<String>) -> Result<String> {
    if let Some(p) = explicit.or_else(|| env::var("ROCKCHIP_PORT").ok()) {
        return Ok(p);
    }
    let ports = serialport::available_ports().map_err(|e| e.to_string())?;
    let usb: Vec<_> = ports
        .into_iter()
        .filter(|p| matches!(p.port_type, serialport::SerialPortType::UsbPort(_)))
        .filter(|p| !loader::is_board(p))
        .map(|p| p.port_name)
        .collect();
    match usb.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err("no USB serial port found; set ROCKCHIP_PORT or pass --port".into()),
        many => Err(format!(
            "several USB serial ports ({}); set ROCKCHIP_PORT",
            many.join(", ")
        )),
    }
}

fn wait_for_maskrom(limit: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < limit {
        if maskrom::present() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Gets the boot ROM ready for code: it may be already, or the board may need
/// its power cut.
fn reach_maskrom() -> Result<()> {
    if ready() {
        return Ok(());
    }
    let Ok(cycle) = env::var("ROCKCHIP_POWER_CYCLE") else {
        return Err(
            "the boot ROM is not ready: no MaskROM device on USB, or a program is still \
             running. Cut the board's USB power (with the SD card out it comes back in \
             MaskROM), or set ROCKCHIP_POWER_CYCLE to a command that does"
                .into(),
        );
    };
    eprintln!("rockchip-run: power-cycling with `{cycle}`");
    let status = shell(&cycle)
        .status()
        .map_err(|e| format!("running `{cycle}`: {e}"))?;
    if !status.success() {
        return Err(format!("`{cycle}` failed: {status}"));
    }
    if wait_for_maskrom(POWER_CYCLE_WAIT) && ready() {
        Ok(())
    } else {
        Err("the boot ROM is still not ready after the power cycle; is the SD card out?".into())
    }
}

/// Whether a MaskROM device is on USB and its boot ROM runs code.
fn ready() -> bool {
    maskrom::present() && maskrom::MaskRom::open().is_ok_and(|mut rom| rom.ping())
}

fn shell(command: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", command]);
        c
    }
}

/// Sends the DDR blob, for a program that runs in DRAM: the boot ROM runs it
/// and it returns once DRAM works.
fn set_up_dram(rom: &mut maskrom::MaskRom, ddr: Option<String>) -> Result<()> {
    let path = ddr
        .or_else(|| env::var("ROCKCHIP_DDR_BLOB").ok())
        .unwrap_or_else(|| DEFAULT_DDR_BLOB.into());
    let blob = std::fs::read(&path)
        .map_err(|e| format!("DDR blob {path}: {e} (scripts/fetch-rkbin.sh downloads it)"))?;
    let start = Instant::now();
    if !rom.upload(maskrom::CODE_SRAM, &blob)? {
        return Err(format!(
            "the DDR blob {path} did not return to the boot ROM"
        ));
    }
    eprintln!(
        "rockchip-run: DRAM set up by {path} in {:.2} s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

/// Prints console lines, timed from `start`; returns whether a line matched
/// `until`.
fn console(
    port: &mut dyn serialport::SerialPort,
    start: Instant,
    until: &[String],
    timeout: Duration,
    mut input: Option<Input>,
) -> bool {
    let mut line = Vec::new();
    let mut buf = [0u8; 256];
    while until.is_empty() || start.elapsed() < timeout {
        let Ok(n) = port.read(&mut buf) else { continue };
        for &b in &buf[..n] {
            match b {
                b'\n' => {
                    let text = String::from_utf8_lossy(&line);
                    println!("[{:8.3}] {text}", start.elapsed().as_secs_f64());
                    if until.iter().any(|u| matches(&text, u)) {
                        return true;
                    }
                    if input.as_ref().is_some_and(|i| text.contains(&i.after)) {
                        type_lines(port, input.take().map(|i| i.lines));
                    }
                    line.clear();
                }
                b'\r' => {}
                _ => line.push(b),
            }
        }
    }
    false
}

/// Types `lines` into the console from another thread, `INPUT_GAP` apart,
/// so the console keeps being read meanwhile.
fn type_lines(port: &dyn serialport::SerialPort, lines: Option<Vec<String>>) {
    let (Some(lines), Ok(mut out)) = (lines, port.try_clone()) else {
        eprintln!("rockchip-run: cannot type into the console");
        return;
    };
    std::thread::spawn(move || {
        for l in lines {
            std::thread::sleep(INPUT_GAP);
            if out
                .write_all(
                    format!(
                        "{l}
"
                    )
                    .as_bytes(),
                )
                .is_err()
            {
                return;
            }
        }
    });
}

/// Whether `text` contains `pattern` not followed by a letter or digit, so
/// that `tick 2` does not match `tick 20`.
fn matches(text: &str, pattern: &str) -> bool {
    text.match_indices(pattern).any(|(i, _)| {
        !text[i + pattern.len()..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric)
    })
}

/// Appends the Linux payload after the program's memory, where `dram-linux-boot`
/// looks for it.
fn append_linux(
    image: &mut Vec<u8>,
    place: Place,
    mem_size: u64,
    dir: &str,
    bl31: Option<&str>,
) -> Result<()> {
    if place != Place::Dram {
        return Err("--linux needs a program in DRAM (dram-linux-boot)".into());
    }
    let (payload, parts) = linux::pack(&linux::Options {
        dir: std::path::Path::new(dir),
        bl31: std::path::Path::new(bl31.unwrap_or(DEFAULT_BL31)),
        baud: BAUD,
    })?;
    let at = append_payload(image, mem_size, payload)?;
    for p in parts {
        eprintln!("rockchip-run: {p}");
    }
    eprintln!(
        "rockchip-run: Linux payload at {at:#x}, {} bytes in all",
        image.len()
    );
    Ok(())
}

/// Appends `payload` after `dram-linux-boot`'s memory, where it looks for
/// it; returns where it starts.
fn append_payload(image: &mut Vec<u8>, mem_size: u64, payload: Vec<u8>) -> Result<u64> {
    let at = mem_size.next_multiple_of(linux::PAYLOAD_ALIGN);
    image.resize(usize::try_from(at).map_err(|e| e.to_string())?, 0);
    image.extend(payload);
    if image.len() as u64 > DRAM_END {
        return Err(format!(
            "dram-linux-boot and its payload take {:#x} bytes, past {DRAM_END:#x}",
            image.len()
        ));
    }
    Ok(at)
}

/// Installs the resident loader through the boot ROM, if it and
/// `dram-linux-boot` are built beside `elf`: the DDR blob, then
/// `dram-linux-boot` with the loader as its payload, which it copies to the
/// top of DRAM and starts. Returns the loader's port, or `None` if they are
/// not built.
/// The resident loader behind `dram-linux-boot` beside it, which runs at
/// the start of DRAM, copies the loader to its own address and starts it.
fn loader_image(loader_elf: &Path) -> Result<Vec<u8>> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let stub_elf = loader_elf.with_file_name("dram-linux-boot");
    let (_, mut stub, stub_mem) = load_elf(&path(&stub_elf))?;
    let (base, image, mem, entry) = read_elf(&path(loader_elf))?;
    let payload = linux::copy_and_run(base, image, mem, entry);
    append_payload(&mut stub, stub_mem, payload)?;
    Ok(stub)
}

fn install_loader(elf: &str, ddr: Option<String>) -> Result<Option<String>> {
    let dir = Path::new(elf).parent().unwrap_or(Path::new("."));
    let (loader_elf, stub_elf) = (dir.join("dram-loader"), dir.join("dram-linux-boot"));
    if !loader_elf.is_file() || !stub_elf.is_file() {
        eprintln!(
            "rockchip-run: no loader beside the program (cargo build --release --features usb \
             --bins builds it); the boot ROM runs it"
        );
        return Ok(None);
    }
    let stub = loader_image(&loader_elf)?;
    let base = read_elf(&loader_elf.to_string_lossy())?.0;
    reach_maskrom()?;
    let mut rom = maskrom::MaskRom::open()?;
    set_up_dram(&mut rom, ddr)?;
    let start = Instant::now();
    rom.upload(maskrom::CODE_DRAM, &stub)?;
    let port = loader::wait(LOADER_WAIT)
        .ok_or("the loader did not come up on USB; its console output is on the board's UART2")?;
    eprintln!(
        "rockchip-run: loader installed at {base:#x} in {:.2} s, on {port}",
        start.elapsed().as_secs_f64()
    );
    Ok(Some(port))
}

/// Writes a card image for `--sd-image` to `out`.
fn write_sd_image(elf: &str, ddr: Option<String>, out: &str) -> Result<()> {
    let card = sd_card_image(elf, ddr)?;
    std::fs::write(out, &card).map_err(|e| format!("{out}: {e}"))?;
    eprintln!("rockchip-run: {out}: {} bytes, {elf}", card.len());
    Ok(())
}

/// A card image that boots `elf`: zeros up to block 64, then the idblock.
fn sd_card_image(elf: &str, ddr: Option<String>) -> Result<Vec<u8>> {
    // The loader runs at the top of DRAM; the boot ROM loads only to its
    // start, so the card holds it behind the stub that moves it there.
    let image = if Path::new(elf).file_name() == Some("dram-loader".as_ref()) {
        loader_image(Path::new(elf))?
    } else {
        let (place, image, _) = load_elf(elf)?;
        if place != Place::Dram {
            return Err(format!(
                "{elf}: an SD card image needs a program linked with link-dram.x"
            ));
        }
        image
    };
    let path = ddr
        .or_else(|| env::var("ROCKCHIP_DDR_BLOB").ok())
        .unwrap_or_else(|| DEFAULT_DDR_BLOB.into());
    let blob = std::fs::read(&path).map_err(|e| format!("DDR blob {path}: {e}"))?;
    sdimage::build(&blob, &image)
}

/// What goes through the loader, and how it starts.
enum Plan {
    /// A program, run where it is linked.
    Run { place: Place, image: Vec<u8> },
    /// A slot image, stored to the card's spare slot and booted.
    Slot(Vec<u8>),
    /// `dram-sd-boot` and the idblock it writes to the card.
    SdBoot { program: Vec<u8>, file: Vec<u8> },
}

/// The slot image of a program linked for DRAM.
fn slot_image(elf: &str) -> Result<Vec<u8>> {
    let (place, image, _) = load_elf(elf)?;
    if place != Place::Dram {
        return Err(format!(
            "{elf}: a slot needs a program linked with link-dram.x"
        ));
    }
    #[expect(clippy::cast_possible_truncation, reason = "DRAM_LOAD is 0")]
    ab_boot::slot::build(&slots::LAYOUT, DRAM_LOAD as u32, &image, &[])
        .map_err(|e| format!("{elf}: not a slot: {e:?}"))
}

/// Writes the signed update of the program `elf` to `out`.
fn write_update(elf: &str, out: &str) -> Result<()> {
    let image = slot_image(elf)?;
    let product = symbol(elf, "UPDATE_PRODUCT", 16)?;
    let name: Vec<u8> = product.iter().copied().take_while(|&b| b != 0).collect();
    let version = symbol(elf, "UPDATE_VERSION", 8)?;
    let version = u64::from_le_bytes(version.try_into().map_err(|_| "UPDATE_VERSION")?);
    if version == 0 {
        return Err(format!("{elf}: no version (UPDATE_VERSION is 0)"));
    }
    if name.is_empty() {
        return Err(format!("{elf}: no product name (UPDATE_PRODUCT)"));
    }
    let update = ab_boot::update::sign(&name, version, &image, &signing_key()?);
    std::fs::write(out, &update).map_err(|e| format!("{out}: {e}"))?;
    eprintln!(
        "rockchip-run: {out}: {} {}.{}.{}, {} bytes",
        String::from_utf8_lossy(&name),
        version >> 48,
        (version >> 32) & 0xFFFF,
        version & 0xFFFF_FFFF,
        update.len()
    );
    Ok(())
}

/// The update signing key, from `UPDATE_SIGNING_KEY`: 32 bytes in hex.
fn signing_key() -> Result<[u8; 32]> {
    let text = env::var("UPDATE_SIGNING_KEY").map_err(|_| "UPDATE_SIGNING_KEY is not set")?;
    let text = text.trim();
    let bytes: Option<Vec<u8>> = (0..text.len())
        .step_by(2)
        .map(|i| {
            text.get(i..i + 2)
                .and_then(|b| u8::from_str_radix(b, 16).ok())
        })
        .collect();
    bytes
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| "UPDATE_SIGNING_KEY is not 32 bytes in hex".into())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").ok();
        s
    })
}

/// The `len` bytes of the symbol `name` in the program `elf`, as loaded.
fn symbol(elf: &str, name: &str, len: usize) -> Result<Vec<u8>> {
    use object::ObjectSymbol as _;
    let data = std::fs::read(elf).map_err(|e| format!("{elf}: {e}"))?;
    let file = object::File::parse(&*data).map_err(|e| format!("{elf}: {e}"))?;
    let address = file
        .symbols()
        .find(|s| s.name() == Ok(name))
        .ok_or_else(|| format!("{elf}: no {name}: not a program that takes updates"))?
        .address();
    file.segments()
        .find_map(|s| {
            let at = usize::try_from(address.checked_sub(s.address())?).ok()?;
            s.data().ok()?.get(at..at + len).map(<[u8]>::to_vec)
        })
        .ok_or_else(|| format!("{elf}: {name} is not in the program's data"))
}

/// `dram-sd-boot` beside `loader_elf`, and the idblock of a card that boots
/// `loader_elf`, as a file: a 32-bit length, then the bytes.
fn sd_boot_plan(loader_elf: &str, ddr: Option<String>) -> Result<Plan> {
    let card = sd_card_image(loader_elf, ddr)?;
    let idblock = &card[slots::IDBLOCK_START * 512..];
    let mut file = u32::try_from(idblock.len())
        .map_err(|_| "the idblock is too large")?
        .to_le_bytes()
        .to_vec();
    file.extend_from_slice(idblock);
    let helper = Path::new(loader_elf).with_file_name("dram-sd-boot");
    let (place, program, _) = load_elf(&helper.to_string_lossy())?;
    if place != Place::Dram {
        return Err(format!("{}: not linked for DRAM", helper.display()));
    }
    Ok(Plan::SdBoot { program, file })
}

/// Sends `plan` through the loader on `loader_port` and starts it; says
/// what it sent.
fn send(loader_port: &str, plan: Plan) -> Result<String> {
    let mut loader = loader::Loader::open(loader_port)?;
    let staging = slots::STAGING;
    Ok(match plan {
        Plan::Run { place, image } => {
            let at = match place {
                Place::Sram => SRAM_LOAD,
                Place::Dram => DRAM_LOAD,
            };
            loader.write(at, &image)?;
            loader.run(at)?;
            format!("{} bytes; it runs at {at:#x}", image.len())
        }
        Plan::Slot(slot) => {
            loader.write(staging, &slot)?;
            let len = u32::try_from(slot.len()).map_err(|_| "the slot is too large")?;
            let index = loader.store(staging, len)?;
            loader.boot()?;
            format!(
                "a {}-byte slot image; slot {} boots on trial",
                slot.len(),
                if index == 0 { "A" } else { "B" }
            )
        }
        Plan::SdBoot { program, file } => {
            loader.write(staging, &file)?;
            loader.write(DRAM_LOAD, &program)?;
            loader.run(DRAM_LOAD)?;
            format!("dram-sd-boot and a {}-byte idblock", file.len() - 4)
        }
    })
}

fn run() -> Result<bool> {
    let args = parse_args()?;
    if let Some(out) = &args.sd_image {
        write_sd_image(&args.elf, args.ddr.clone(), out)?;
        return Ok(true);
    }
    if let Some(out) = &args.update {
        write_update(&args.elf, out)?;
        return Ok(true);
    }
    let plan = if args.slot {
        Plan::Slot(slot_image(&args.elf)?)
    } else if args.sd_boot {
        sd_boot_plan(&args.elf, args.ddr.clone())?
    } else {
        let (place, mut image, mem_size) = load_elf(&args.elf)?;
        if let Some(dir) = &args.linux {
            append_linux(&mut image, place, mem_size, dir, args.bl31.as_deref())?;
        }
        Plan::Run { place, image }
    };
    let name = pick_port(args.port)?;
    // Open the console first, so nothing the program prints is lost.
    let mut port = serialport::new(&name, BAUD)
        .timeout(Duration::from_millis(50))
        .open()
        .map_err(|e| format!("{name}: {e}"))?;
    eprintln!("rockchip-run: {} on {name}", args.elf);
    let via_loader = if args.no_loader {
        None
    } else if let Some(p) = loader::find() {
        Some(p)
    } else if hand_back::request()? {
        // A program booted from the SD card, such as the call bridge, is
        // on USB with its own device: it goes back to the loader.
        eprintln!("rockchip-run: asked the running program for the loader");
        Some(loader::wait(LOADER_WAIT).ok_or("the loader did not come back on USB")?)
    } else if let Some(p) = loader::wait(LOADER_RETURN) {
        // A program that just ended takes this long to be the loader on USB
        // again: its restart, enumeration and the PC's driver.
        Some(p)
    } else {
        install_loader(&args.elf, args.ddr.clone())?
    };
    if let Some(loader_port) = via_loader {
        port.clear(serialport::ClearBuffer::Input)
            .map_err(|e| e.to_string())?;
        let start = Instant::now();
        let (until, timeout) = (args.until, args.timeout);
        let input = args.input;
        let reader = std::thread::spawn(move || console(&mut *port, start, &until, timeout, input));
        let sent = send(&loader_port, plan)?;
        eprintln!(
            "rockchip-run: sent {sent} through the loader on {loader_port} in {:.2} s",
            start.elapsed().as_secs_f64(),
        );
        return reader
            .join()
            .map_err(|_| "the console reader panicked".to_string());
    }
    let Plan::Run { place, image } = plan else {
        return Err("--slot and --sd-boot need the loader on USB".into());
    };
    reach_maskrom()?;
    let mut rom = maskrom::MaskRom::open()?;
    let (code, at) = match place {
        Place::Sram => (maskrom::CODE_SRAM, SRAM_LOAD),
        Place::Dram => {
            set_up_dram(&mut rom, args.ddr)?;
            (maskrom::CODE_DRAM, DRAM_LOAD)
        }
    };
    // Drop what came before (the DDR blob prints at 1.5 Mbaud: noise here),
    // then read the console while the program goes over, since one that
    // never returns starts running before the last transfer gives up.
    port.clear(serialport::ClearBuffer::Input)
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let (until, timeout) = (args.until, args.timeout);
    let input = args.input;
    let reader = std::thread::spawn(move || console(&mut *port, start, &until, timeout, input));
    let returned = match rom.upload(code, &image) {
        Ok(r) => r,
        // A program in the SRAM runs while its transfer is still open, so a
        // failure at the end (it reset the chip, say) is not the program's:
        // keep reading the console.
        Err(e) if place == Place::Sram => {
            eprintln!("rockchip-run: {e}; reading the console on");
            false
        }
        Err(e) => return Err(e),
    };
    eprintln!(
        "rockchip-run: sent {} bytes in {:.2} s; the boot ROM runs it at {at:#x}{}",
        image.len(),
        start.elapsed().as_secs_f64(),
        // The boot ROM ends a 0x472 transfer before it calls the program.
        if returned && place == Place::Sram {
            "; it returned"
        } else {
            ""
        },
    );
    reader
        .join()
        .map_err(|_| "the console reader panicked".to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            eprintln!("rockchip-run: timed out");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("rockchip-run: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn until_needs_the_whole_number() {
        assert!(matches("tick 2", "tick 2"));
        assert!(!matches("tick 20", "tick 2"));
        assert!(matches("tick 20, tick 2.", "tick 2"));
    }

    #[test]
    fn until_may_end_in_punctuation_or_space() {
        assert!(matches("dram: 960 words", "dram:"));
        assert!(matches("SDIO id c8a1:0082", "SDIO id"));
    }
}
