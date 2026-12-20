//! The call recorder's bridge: the board is a USB headset to the phone on
//! its OTG port ([`Headset`], device side) and drives USB audio earphones
//! on its host port ([`rockchip_hal::uac`], host side), and moves the call
//! between them. A PC can stand in for the phone: what it plays into "Call
//! Recorder" comes out of the earphones, and their microphone is what it
//! records.
//!
//! # Two clocks
//!
//! The phone's packets come on the phone's frames, the earphones' on the
//! board's; the two crystals differ by up to about 100 ppm. Both ways a
//! buffer absorbs the difference, and its level steers the side the board
//! does not clock:
//!
//! * Downlink, phone to earpiece: the earpiece takes six samples each
//!   microframe on the board's clock. The feedback endpoint asks the phone
//!   for slightly more than 48 samples a millisecond while the buffer's
//!   smoothed level is below [`DOWN_TARGET`], slightly fewer above it.
//!   Windows follows feedback only part of the way, so when the level
//!   still strays more than [`SLIP`] the earpiece repeats or skips a
//!   sample, at most one each [`SLIP_PACKETS`].
//! * Uplink, microphone to phone: the microphone gives six frames each
//!   microframe. Each packet to the phone carries 48 samples, or 47 or 49
//!   while the buffer is more than [`STEP`] below or above [`UP_TARGET`].
//!
//! The phone's side moves packets in groups of four, 4 ms
//! (`dwc3_device::layout::ISO_GROUP`), so both levels swing by a group.
//!
//! # The microphone
//!
//! Its two channels are averaged, a high-pass filter takes out its DC
//! offset, and it is raised by 12 dB. The Linux prototype's `asound.conf`
//! raised it by 20 dB, which clipped loud speech, for the phone and the
//! recording alike.
//!
//! # Recording
//!
//! While the phone has the microphone open, a call is on, and goes to the
//! SD card as a stereo WAV file, `CALLnnnn.WAV` ([`Recorder`]): the left
//! channel is what the microphone said (after the filter), the right what
//! went to the earpiece. Both run on the earphones' clock, so each
//! microphone sample is paired with the earpiece sample of its turn. The
//! card gets a FAT32 partition after the program slots the first time
//! ([`fat32::make_partition`]), and a PC reads it.
//!
//! Every ten seconds the console prints both buffers' levels, the
//! feedback, packets each way and intervals missed, without stalling the
//! streams ([`Backlog`]).

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    fat32, loader, mmu,
    mtp::{Failure, Identity, Object, Store, event},
    recorder::{Event, Recorder},
    sd::{self, BLOCK_SIZE, Block, Card},
    sdmmc, slots, timer, typec,
    uac::{self, Stream},
    uart::{Backlog, CONSOLE_BAUD, Uart2},
    updates::{self, Outcome},
    usb::{
        self, DmaArea, Dwc3, Timer as DeviceTimer,
        audio::{
            FEEDBACK_IN, Headset, MICROPHONE_IN, NOMINAL_FEEDBACK, SAMPLE_BYTES, SPEAKER_OUT,
            feedback,
        },
        dwc3_device::{Controller as Device, Parts as DeviceParts, layout::AREA_BYTES},
        mtp::{Link, Request},
    },
    usb_host::{
        self, Timer, Uncached, Xhci,
        xhci_host::{
            Parts,
            host::{Data, Endpoint, Error, Host, Place, RootReset, Target},
            usb::{CONFIGURATION, Configuration, DEVICE, Setup, is_control_packet},
            xhci::{Controller, area_bytes},
        },
    },
    wdt,
};

rockchip_hal::entry!(main);

/// Two minutes on the bench, through the loader; booted from an SD card,
/// it runs until it is switched off.
const RUN_US: u64 = 120_000_000;
const REPORT_US: u64 = 10_000_000;
/// How long to wait for the earphones.
const WAIT_US: u64 = 20_000_000;
/// How long the PC gets to finish its hand-back request before the device
/// leaves the bus.
const HAND_BACK_US: u64 = 20_000;
/// The wait after a connection before its reset, as USB 2.0 asks.
const DEBOUNCE_US: u64 = 100_000;
/// Port resets tried, each after an unplug and replug of the CC lines.
const RESETS: u32 = 3;
/// The sampling rate both ways.
const RATE: u32 = 48_000;
/// Each buffer's samples: 100 ms.
const BUFFER: usize = 4800;
/// The downlink's level: 8 ms, two of the phone's groups of packets.
const DOWN_TARGET: usize = 384;
/// The uplink's level: 4 ms.
const UP_TARGET: usize = 192;
/// How far from [`UP_TARGET`] the uplink packet changes by a sample: 1 ms.
const STEP: usize = 48;
/// How far the downlink's smoothed level may stray before the earpiece
/// repeats or skips a sample: 2 ms.
const SLIP: usize = 96;
/// Earpiece packets between two slips: 100 ms, so 10 samples a second,
/// 200 ppm.
const SLIP_PACKETS: u32 = 800;
/// The feedback's furthest from 48 samples a millisecond: a sixteenth of
/// a sample (0.13%), in 16.16. Two crystals differ by far less; a wider
/// swing set the downlink swinging from limit to limit.
const FEEDBACK_SWING: i64 = 1 << 12;
/// Earpiece packets kept queued: 10 ms at one a microframe, so a step
/// that keeps the loop away that long, such as an SD card read, leaves
/// the earpiece something to play.
const EARPIECE_QUEUED: usize = 80;
/// The high-pass filter's pole, 0.995 in Q15: a corner near 40 Hz.
const POLE: i32 = 32_604;
/// The microphone's gain: +12 dB.
const GAIN: i32 = 4;

#[repr(C, align(4096))]
struct Area([u8; AREA_BYTES]);

static mut AREA: Area = Area([0; AREA_BYTES]);

/// The recording's buffer: 1 MiB, 5.5 s, past the longest a card takes to
/// write a cluster.
static mut RECORDING: [Block; 2048] = [[0; BLOCK_SIZE]; 2048];
/// Card steps shorter than this did not wait for the card: MTP steps this
/// short are not reported, and one of the recording's this long keeps
/// MTP off the card for a pass.
const MTP_QUICK_US: u64 = 200;

/// What this program takes updates for, and its version: `rockchip-run
/// --update` reads both from the program to sign an update of it.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
#[used]
static UPDATE_PRODUCT: [u8; 16] = *b"call-recorder\0\0\0";
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
#[used]
static UPDATE_VERSION: u64 = decimal(env!("FIRMWARE_VERSION_NUMBER"));
/// The keys updates may be signed with: the release workflow's
/// (`CALL_RECORDER_UPDATE_KEY`).
const UPDATE_KEYS: &[updates::PublicKey] = &[[
    0xb4, 0xfb, 0xfe, 0x23, 0x8d, 0x8e, 0xcd, 0x59, 0x0c, 0x52, 0x64, 0xec, 0x25, 0xe6, 0x2d, 0x8f,
    0x94, 0xe6, 0x2b, 0x55, 0x69, 0x96, 0x6d, 0xdc, 0x9d, 0x7a, 0x31, 0xc0, 0x65, 0xc0, 0xca, 0x80,
]];

/// The recordings' volume label.
const LABEL: [u8; 11] = *b"CALLS      ";
/// How long a recording gets to reach the card at the end of a run.
const FINISH_US: u64 = 5_000_000;

/// Samples waiting to go one way. It hands out nothing until it has
/// reached its target (primed), and starts over when it runs empty.
struct Samples {
    ring: [i16; BUFFER],
    target: usize,
    /// The last sample handed out.
    last: i16,
    start: usize,
    fill: usize,
    primed: bool,
    /// Samples dropped because it was full.
    dropped: u32,
    /// Times it ran empty.
    dry: u32,
    /// Its lowest level, primed, since [`Samples::low`] last reset it.
    lowest: usize,
}

impl Samples {
    const fn new(target: usize) -> Self {
        Self {
            ring: [0; BUFFER],
            target,
            last: 0,
            start: 0,
            fill: 0,
            primed: false,
            dropped: 0,
            dry: 0,
            lowest: BUFFER,
        }
    }

    fn clear(&mut self) {
        self.start = 0;
        self.fill = 0;
        self.primed = false;
    }

    fn push(&mut self, sample: i16) {
        if self.fill == BUFFER {
            self.dropped += 1;
            return;
        }
        self.ring[(self.start + self.fill) % BUFFER] = sample;
        self.fill += 1;
        self.primed |= self.fill >= self.target;
    }

    /// Its lowest level since the last call, and starts over.
    fn low(&mut self) -> usize {
        core::mem::replace(&mut self.lowest, BUFFER)
    }

    /// The next sample, or silence while it is not primed.
    fn take(&mut self) -> i16 {
        if !self.primed || self.fill == 0 {
            self.dry += u32::from(self.primed);
            self.primed = false;
            return 0;
        }
        self.lowest = self.lowest.min(self.fill - 1);
        let sample = self.ring[self.start];
        self.last = sample;
        self.start = (self.start + 1) % BUFFER;
        self.fill -= 1;
        sample
    }
}

static mut DOWN: Samples = Samples::new(DOWN_TARGET);
static mut UP: Samples = Samples::new(UP_TARGET);
/// Earpiece samples waiting for the microphone's, to be recorded with them.
static mut EAR: Samples = Samples::new(1);

/// The downlink's level, averaged over about 32 ms (256 earpiece
/// packets): longer than the phone's groups of packets.
#[derive(Default)]
struct Smoothed {
    /// The level, with 8 more bits.
    value: i64,
}

impl Smoothed {
    fn add(&mut self, level: usize) {
        let level = i64::try_from(level).unwrap_or(0) << 8;
        self.value += (level - self.value) >> 8;
    }

    fn level(&self) -> usize {
        usize::try_from(self.value >> 8).unwrap_or(0)
    }
}

/// The microphone's high-pass filter and gain.
#[derive(Default)]
struct Filter {
    last_in: i32,
    /// The last output, with 16 more bits: whole samples alone round the
    /// decay toward minus infinity, and it settles below zero.
    last_out: i64,
}

impl Filter {
    fn run(&mut self, sample: i32) -> i16 {
        let out =
            (i64::from(sample - self.last_in) << 16) + ((self.last_out * i64::from(POLE)) >> 15);
        self.last_in = sample;
        self.last_out = out;
        let gained = ((out * i64::from(GAIN)) + (1 << 15)) >> 16;
        i16::try_from(gained.clamp(i64::from(i16::MIN), i64::from(i16::MAX))).unwrap_or(0)
    }
}

/// The feedback for a downlink buffer holding `level` samples: 48 a
/// millisecond, plus a sample for every 1024 it is short of
/// [`DOWN_TARGET`].
fn rate_for(level: usize) -> u32 {
    let short = i64::try_from(DOWN_TARGET).unwrap_or(0) - i64::try_from(level).unwrap_or(0);
    let swing = (short << 16 >> 10).clamp(-FEEDBACK_SWING, FEEDBACK_SWING);
    u32::try_from(i64::from(NOMINAL_FEEDBACK) + swing).unwrap_or(NOMINAL_FEEDBACK)
}

/// The uplink packet's samples for a buffer holding `level`.
fn uplink_samples(level: usize) -> usize {
    if level > UP_TARGET + STEP {
        49
    } else if level + STEP < UP_TARGET {
        47
    } else {
        48
    }
}

#[allow(clippy::too_many_lines, reason = "one program's loop, as the others")]
fn main() -> ! {
    timer::init();
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(
        uart,
        "\nrockchip-hal {} call-bridge: EL{}",
        env!("FIRMWARE_VERSION"),
        timer::current_el()
    )
    .ok();

    // The earphones first: once the phone sees a headset, it may call.
    let Some(bytes) = area_bytes(&Xhci) else {
        fail(&mut uart, "too many scratchpad pages");
    };
    let Some(memory) = Uncached::take(bytes) else {
        fail(&mut uart, "the host's memory does not fit");
    };
    match typec::source() {
        Ok(id) => writeln!(uart, "call-bridge: USB-C controller {id:#04x}: source").ok(),
        Err(e) => writeln!(uart, "call-bridge: USB-C controller: {e:?}").ok(),
    };
    usb_host::power_up();
    let mut hc = match Controller::start(Parts {
        registers: Xhci,
        memory,
        clock: Timer,
    }) {
        Ok(c) => c,
        Err((error, _)) => {
            writeln!(uart, "call-bridge: failed: {error:?}").ok();
            end();
        }
    };
    let Some((target, control, microphone, earpiece)) = find(&mut hc, &mut uart) else {
        fail(&mut uart, "no headset on the host port");
    };
    let (mic, ear) =
        match open_streams(&mut hc, &mut uart, &target, control, &microphone, &earpiece) {
            Ok(pair) => pair,
            Err(e) => {
                writeln!(uart, "call-bridge: failed: earphones: {e:?}").ok();
                end();
            }
        };

    // Booted from a slot, it works this far: keep booting it. Before the
    // phone's side, which must not wait on the card.
    match slots::confirm() {
        Ok(Some(slot)) => writeln!(uart, "call-bridge: slot {slot} confirmed").ok(),
        Ok(None) => None,
        Err(e) => writeln!(uart, "call-bridge: confirming the slot: {e}").ok(),
    };
    // The recordings' card: still before the phone, as formatting it the
    // first time takes seconds.
    let mut recording = match recorder() {
        Ok((card, recorder, mib)) => {
            writeln!(uart, "call-bridge: recording calls to the card's {mib} MiB").ok();
            Some((card, recorder))
        }
        Err(e) => {
            writeln!(uart, "call-bridge: not recording: {e}").ok();
            None
        }
    };

    // An update copied while the phone last had the board: before the
    // phone's side, which it would only interrupt.
    if let Some((card, rec)) = recording.as_mut()
        && install_update(card, rec, &mut uart)
    {
        loader::set_slot_boot(true);
        end();
    }

    // Then the phone's side.
    if let Err(status) = usb::stop_boot_rom_device() {
        writeln!(
            uart,
            "call-bridge: failed: the boot ROM's device did not halt, DSTS {status:#010x}"
        )
        .ok();
        end();
    }
    usb::set_up_phy();
    #[allow(unsafe_code)]
    // SAFETY: the one reference to the area, taken once, before anything
    // else could.
    let area: &'static mut [u8] = unsafe { &mut (*core::ptr::addr_of_mut!(AREA)).0 };
    #[allow(unsafe_code)]
    // SAFETY: as above, for the buffers.
    let (down, up, ear_q): (
        &'static mut Samples,
        &'static mut Samples,
        &'static mut Samples,
    ) = unsafe {
        (
            &mut *core::ptr::addr_of_mut!(DOWN),
            &mut *core::ptr::addr_of_mut!(UP),
            &mut *core::ptr::addr_of_mut!(EAR),
        )
    };
    let mut phone = match Device::start(DeviceParts {
        registers: Dwc3,
        memory: DmaArea::new(area),
        clock: DeviceTimer,
    }) {
        Ok(c) => c,
        Err((error, _parts)) => {
            writeln!(uart, "call-bridge: failed: {error:?}").ok();
            end();
        }
    };
    writeln!(uart, "call-bridge: running, waiting for the phone").ok();

    let mut headset = Headset::new("rockchip-hal");
    let mut link = Link::new();
    let identity = Identity {
        manufacturer: "Zomp",
        model: "Call Recorder",
        version: env!("FIRMWARE_VERSION"),
        serial: "rockchip-hal",
    };
    let mut in_session = false;
    let mut console = Backlog::new();
    let mut filter = Filter::default();
    let mut packet = [0u8; 128];
    let frames = earpiece.frames_per_interval(RATE) as usize;
    let frame_bytes = earpiece.frame_bytes();
    let (mut heard, mut said, mut to_ear, mut from_mic) = (0u32, 0u32, 0u32, 0u32);
    let (mut heard_samples, mut said_samples) = (0u64, 0u64);
    let mut smoothed = Smoothed::default();
    let mut next_slip = 0;
    // Samples repeated and skipped.
    let mut slips = [0u32; 2];
    let mut next_report = timer::now_us() + REPORT_US;
    let mut mtp_longest = 0;
    let mut card_waited = false;
    let mut after_copy = updates::AfterCopy::default();
    // Sent by the PC, a run ends and returns to the loader; booted from a
    // slot, it runs until power-off.
    let end_at = if loader::installed() && slots::booted_from().is_none() {
        timer::now_us() + RUN_US
    } else {
        u64::MAX
    };
    let mut failure = None;
    while timer::now_us() < end_at {
        // Booted from a slot, it runs under the watchdog.
        wdt::feed();
        // The phone's side.
        let notice = match phone.on_interrupt(&mut headset) {
            Ok(n) => n,
            Err(error) => {
                failure = Some("the phone's controller");
                writeln!(console, "call-bridge: phone: {error:?}").ok();
                break;
            }
        };
        // A locked board's loader takes nothing over USB: going back to it
        // would only restart the board.
        if !cfg!(feature = "locked") && headset.hand_back_requested() {
            writeln!(console, "call-bridge: the PC asked for the loader").ok();
            leave(&mut phone, &mut headset, false, || {
                finish(&mut recording, &mut console);
                console.finish(&mut uart);
            });
        }
        // A copy ended: perhaps an update, installed between calls once
        // the host has its answers. MTP waits meanwhile. The phone's audio
        // counts as busy: a call, or one ringing.
        let now = timer::now_us();
        if link.busy() || headset.speaker_open() || headset.microphone_open() {
            after_copy.busy(now);
        }
        if let Some((_, rec)) = recording.as_mut()
            && rec.take_copied()
        {
            after_copy.copied(now);
        }
        if let Some((card, rec)) = recording.as_mut()
            && !rec.busy()
            && after_copy.due(now)
            && install_update(card, rec, &mut console)
        {
            leave(&mut phone, &mut headset, true, || {
                console.finish(&mut uart);
            });
        }
        // MTP: a host browsing the card.
        let request = headset.take_mtp_request();
        if request != Request::None {
            link.reset(request);
        }
        // After a recording step that waited for the card, the streams
        // get a pass before MTP may wait for it too: the two waits back
        // to back could outlast the downlink's buffer.
        if !card_waited {
            let started = timer::now_us();
            match recording.as_mut() {
                Some((card, rec)) => link.poll(&mut phone, &identity, &mut rec.files(card)),
                None => link.poll(&mut phone, &identity, &mut NoCard),
            }
            mtp_longest = mtp_longest.max(timer::now_us() - started);
        }
        if link.in_session() != in_session {
            in_session = link.in_session();
            let state = if in_session { "opened" } else { "closed" };
            writeln!(console, "call-bridge: MTP session {state}").ok();
        }
        if let Some(speed) = notice.connected {
            writeln!(console, "call-bridge: phone connected at {speed:?}").ok();
        }
        if notice.disconnected {
            writeln!(console, "call-bridge: phone disconnected").ok();
            if let Some((_, rec)) = recording.as_mut() {
                rec.stop();
            }
        }
        if notice.interface {
            writeln!(
                console,
                "call-bridge: downlink {}, uplink {}",
                if headset.speaker_open() {
                    "open"
                } else {
                    "closed"
                },
                if headset.microphone_open() {
                    "open"
                } else {
                    "closed"
                },
            )
            .ok();
            if !headset.speaker_open() {
                down.clear();
            }
            if !headset.microphone_open() {
                up.clear();
            }
            if let Some((_, rec)) = recording.as_mut()
                && !headset.microphone_open()
            {
                rec.stop();
            }
        }
        // A call is on while the phone listens to the microphone: record
        // it, once the last call's file is complete.
        if let Some((_, rec)) = recording.as_mut()
            && headset.microphone_open()
            && !rec.busy()
            && rec.start()
        {
            // The earpiece packets already queued play first, unrecorded:
            // silence in their place pairs each microphone sample with the
            // earpiece sample playing as it was heard, and keeps a backlog
            // as deep as theirs for the microphone's bursts to draw on.
            ear_q.clear();
            for _ in 0..hc.iso_queued(ear) * frames {
                ear_q.push(0);
            }
        }
        while let Ok(Some(length)) = phone.iso_read(SPEAKER_OUT, &mut packet) {
            heard += 1;
            heard_samples += (length / SAMPLE_BYTES) as u64;
            for &sample in packet[..length].as_chunks::<2>().0 {
                down.push(i16::from_le_bytes(sample));
            }
        }
        let rate = rate_for(smoothed.level());
        let (bytes, bytes_len) = feedback(headset.speed(), rate);
        while phone.iso_space(FEEDBACK_IN) > 0 {
            if !matches!(phone.iso_write(FEEDBACK_IN, &bytes[..bytes_len]), Ok(true)) {
                break;
            }
        }
        while phone.iso_space(MICROPHONE_IN) > 0 {
            let samples = uplink_samples(up.fill);
            for chunk in packet[..samples * SAMPLE_BYTES].as_chunks_mut::<2>().0 {
                *chunk = up.take().to_le_bytes();
            }
            if !matches!(
                phone.iso_write(MICROPHONE_IN, &packet[..samples * SAMPLE_BYTES]),
                Ok(true)
            ) {
                break;
            }
            said += 1;
            said_samples += samples as u64;
        }

        // The earphones' side.
        if let Err(e) = hc.service(|_| {}) {
            failure = Some("the earphones' controller");
            writeln!(console, "call-bridge: earphones: {e:?}").ok();
            break;
        }
        while let Some(length) = hc.iso_read(mic, &mut packet) {
            from_mic += 1;
            for &frame in packet[..length].as_chunks::<4>().0 {
                let left = i32::from(i16::from_le_bytes([frame[0], frame[1]]));
                let right = i32::from(i16::from_le_bytes([frame[2], frame[3]]));
                let sample = filter.run(i32::midpoint(left, right));
                if headset.microphone_open() {
                    up.push(sample);
                }
                if let Some((_, rec)) = recording.as_mut()
                    && rec.recording()
                {
                    rec.push(sample, ear_q.take());
                }
            }
        }
        while hc.iso_queued(ear) < EARPIECE_QUEUED {
            smoothed.add(down.fill);
            let level = smoothed.level();
            let mut slip = 0;
            if down.primed && to_ear >= next_slip {
                if level + SLIP < DOWN_TARGET {
                    slip = -1;
                } else if level > DOWN_TARGET + SLIP {
                    slip = 1;
                }
            }
            if slip != 0 {
                next_slip = to_ear + SLIP_PACKETS;
                slips[usize::from(slip > 0)] += 1;
            }
            let bytes = frames * frame_bytes;
            for (index, frame) in packet[..bytes]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .enumerate()
            {
                let sample = match (index, slip) {
                    // Repeat the last sample, taking none.
                    (0, -1) => down.last,
                    // Skip one.
                    (0, 1) => {
                        down.take();
                        down.take()
                    }
                    _ => down.take(),
                };
                if recording.as_ref().is_some_and(|(_, rec)| rec.recording()) {
                    ear_q.push(sample);
                }
                let sample = sample.to_le_bytes();
                *frame = [sample[0], sample[1], sample[0], sample[1]];
            }
            if !hc.iso_write(ear, &packet[..bytes]) {
                break;
            }
            to_ear += 1;
        }

        // The card's side: a step of the recording's writes.
        let started = timer::now_us();
        // Every step of the count between calls waits for the card: one
        // pass in two skips it, so that MTP still runs.
        let polled = recording
            .as_mut()
            .filter(|(_, rec)| !(card_waited && rec.counting() && !rec.busy()))
            .map(|(card, rec)| rec.poll(card));
        card_waited = timer::now_us() - started > MTP_QUICK_US;
        if let Some(polled) = polled {
            match polled {
                Ok(Event::None) => {}
                Ok(Event::Started { name, handle }) => {
                    writeln!(console, "call-bridge: recording {}", Name(name)).ok();
                    link.notify(event::OBJECT_ADDED, handle);
                }
                Ok(Event::Discarded) => {
                    writeln!(
                        console,
                        "call-bridge: microphone open under a second: not kept"
                    )
                    .ok();
                }
                Ok(Event::Counted { free }) => {
                    writeln!(console, "call-bridge: the card has {} MiB free", free >> 20).ok();
                }
                Ok(Event::Saved {
                    name,
                    bytes,
                    handle,
                }) => {
                    writeln!(console, "call-bridge: saved {}, {bytes} bytes", Name(name)).ok();
                    link.notify(event::OBJECT_INFO_CHANGED, handle);
                    // The host asks about it next.
                    after_copy.busy(timer::now_us());
                }
                Err(e) => {
                    writeln!(console, "call-bridge: recording failed: {e}").ok();
                    recording = None;
                }
            }
        }

        console.drain(&mut uart);
        if timer::now_us() >= next_report {
            next_report += REPORT_US;
            let (down_low, up_low) = (down.low(), up.low());
            writeln!(
                console,
                "call-bridge: phone heard {heard} ({heard_samples} samples) said {said} \
                 ({said_samples} samples), earpiece {to_ear} mic {from_mic}; \
                 down {} (smoothed {}, low {}, dry {}, repeated {}, skipped {}) up {} (low {}, dry {}) samples, feedback {}.{:03}, dropped down {} up {}, missed \
                 phone down {} up {} earpiece {} mic {}",
                down.fill,
                smoothed.level(),
                down_low,
                down.dry,
                slips[0],
                slips[1],
                up.fill,
                up_low,
                up.dry,
                rate >> 16,
                (u64::from(rate & 0xFFFF) * 1000) >> 16,
                down.dropped,
                up.dropped,
                phone.iso_missed(SPEAKER_OUT),
                phone.iso_missed(MICROPHONE_IN),
                hc.iso_missed(ear),
                hc.iso_missed(mic),
            )
            .ok();
            if let Some((_, rec)) = recording.as_ref() {
                writeln!(
                    console,
                    "call-bridge: recording {}, buffered {} bytes, dropped {} frames",
                    rec.recording(),
                    rec.buffered(),
                    rec.dropped()
                )
                .ok();
            }
            if mtp_longest > MTP_QUICK_US {
                writeln!(console, "call-bridge: MTP's longest step {mtp_longest} us").ok();
            }
            mtp_longest = 0;
        }
    }
    let stopped = phone.stop();
    finish(&mut recording, &mut console);
    hc.control(
        &target,
        &setup(uac::set_interface(microphone.interface, 0), 0),
        Data::None,
    )
    .ok();
    hc.control(
        &target,
        &setup(uac::set_interface(earpiece.interface, 0), 0),
        Data::None,
    )
    .ok();
    hc.close_iso(mic);
    hc.close_iso(ear);
    hc.release(&target);
    let host_stopped = hc.shutdown().map(|_| ()).map_err(|_| ());
    console.finish(&mut uart);
    if console.dropped() > 0 {
        writeln!(
            uart,
            "call-bridge: {} console bytes dropped",
            console.dropped()
        )
        .ok();
    }
    match failure {
        Some(why) => writeln!(uart, "call-bridge: failed: {why}").ok(),
        None => writeln!(
            uart,
            "call-bridge: done, phone {stopped:?}, earphones {host_stopped:?}"
        )
        .ok(),
    };
    end();
}

/// No card, or none that works: MTP shows an empty storage.
struct NoCard;

impl Store for NoCard {
    fn ready(&mut self) -> bool {
        true
    }

    fn can_transfer(&mut self) -> bool {
        true
    }

    fn space(&mut self) -> (u64, u64) {
        (0, 0)
    }

    fn next(&mut self, _: u32) -> Result<Option<Object>, Failure> {
        Ok(None)
    }

    fn object(&mut self, _: u32) -> Result<Object, Failure> {
        Err(Failure::Gone)
    }

    fn read(&mut self, _: u32, _: u32, _: &mut [u8]) -> Result<usize, Failure> {
        Err(Failure::Gone)
    }

    fn delete(&mut self, _: u32) -> Result<(), Failure> {
        Err(Failure::Gone)
    }
}

/// The card's error, as the recorder sees it.
type CardError = fat32::Error<sd::Error<sdmmc::Error>>;

/// Brings up the card, gives it a FAT32 partition after the program slots
/// and formats it if it has none: the card, a recorder on it, and the
/// partition's size in MiB. The recorder counts the free space later,
/// between calls, so that the headset is up sooner.
fn recorder() -> Result<(Card<sdmmc::Host>, Recorder, u64), CardError> {
    let mut card = slots::card()?;
    // A FAT partition over the boot area, as a PC makes them, is already
    // overwritten by the slots: replace it.
    let found = fat32::partition(&mut card)?.filter(|&(start, _)| start >= fat32::PARTITION_START);
    let (start, blocks) = if let Some(found) = found {
        found
    } else {
        // Any number but zero tells this card from others.
        let signature = u32::try_from(timer::now_us() & 0xFFFF_FFFF).unwrap_or(1);
        fat32::make_partition(&mut card, signature)?
    };
    let volume = match fat32::Volume::open(&mut card, start, b"CALL") {
        // New, or its formatting cut short: the boot sector goes last.
        Err(fat32::Error::NoFileSystem) => {
            let serial = u32::try_from(timer::now_us() & 0xFFFF_FFFF).unwrap_or(0);
            fat32::format(&mut card, start, blocks, LABEL, serial, wdt::feed)?;
            fat32::Volume::open(&mut card, start, b"CALL")?
        }
        other => other?,
    };
    #[allow(unsafe_code)]
    // SAFETY: the one reference to the buffer, taken once.
    let ring: &'static mut [Block] = unsafe { &mut *core::ptr::addr_of_mut!(RECORDING) };
    Ok((card, Recorder::new(volume, ring), blocks / 2048))
}

/// Ends the recording, if one is on, and waits a while for it to reach
/// the card.
fn finish(recording: &mut Option<(Card<sdmmc::Host>, Recorder)>, console: &mut Backlog) {
    let Some((card, rec)) = recording.as_mut() else {
        return;
    };
    rec.stop();
    let until = timer::now_us() + FINISH_US;
    while rec.busy() && timer::now_us() < until {
        wdt::feed();
        match rec.poll(card) {
            Ok(Event::Saved { name, bytes, .. }) => {
                writeln!(console, "call-bridge: saved {}, {bytes} bytes", Name(name)).ok();
            }
            Ok(_) => {}
            Err(e) => {
                writeln!(console, "call-bridge: recording failed: {e}").ok();
                break;
            }
        }
    }
}

/// An 8.3 name as a PC shows it.
struct Name([u8; 11]);

impl core::fmt::Display for Name {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        fn part(b: &[u8]) -> &str {
            core::str::from_utf8(b).unwrap_or("?").trim_end()
        }
        write!(f, "{}.{}", part(&self.0[..8]), part(&self.0[8..]))
    }
}

/// Wait for the earphones on a root port, reset and enumerate them: their
/// target, audio control interface and streams. A reset that fails gets
/// the CC lines opened and closed, as an unplug and replug, and another.
fn find<H: Host>(hc: &mut H, uart: &mut Uart2) -> Option<(Target, u8, Stream, Stream)> {
    for attempt in 1..=RESETS {
        let until = timer::now_us() + WAIT_US;
        let port = loop {
            if let Some(port) = (0..hc.ports()).find(|&port| hc.root_port(port).connected) {
                break port;
            }
            if timer::now_us() >= until {
                return None;
            }
            wdt::feed();
            timer::delay_us(10_000);
        };
        timer::delay_us(DEBOUNCE_US);
        if let RootReset::Ready(speed) = hc.reset_root_port(port) {
            hc.clear_root_changes(port);
            let place = Place {
                root_port: port,
                route: 0,
                speed,
                translator: None,
            };
            let mut target = hc.open(&place).ok()?;
            return match enumerate(hc, uart, &mut target) {
                Ok(Some((control, microphone, earpiece))) => {
                    Some((target, control, microphone, earpiece))
                }
                Ok(None) => {
                    hc.release(&target);
                    None
                }
                Err(e) => {
                    writeln!(uart, "call-bridge: earphones: {e:?}").ok();
                    hc.release(&target);
                    None
                }
            };
        }
        writeln!(
            uart,
            "call-bridge: port {port}: reset failed, replugging ({attempt}/{RESETS})"
        )
        .ok();
        if let Err(e) = typec::detach() {
            writeln!(uart, "call-bridge: USB-C controller: {e:?}").ok();
        }
    }
    None
}

/// Address the earphones and read their audio: the control interface and
/// both streams, or `None` if they are not a headset.
fn enumerate<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &mut Target,
) -> Result<Option<(u8, Stream, Stream)>, Error> {
    let mut bytes = [0u8; 8];
    hc.control(
        target,
        &Setup::get_descriptor(DEVICE, 0, 0, 8),
        Data::In(&mut bytes),
    )?;
    let max_packet = if is_control_packet(bytes[7]) {
        u16::from(bytes[7])
    } else {
        64
    };
    hc.assign(target, 1, max_packet)?;
    let mut config = [0u8; 1024];
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, 9),
        Data::In(&mut config[..9]),
    )?;
    let total = Configuration::total_length(&config[..got])
        .map_or(9, usize::from)
        .min(config.len());
    let got = hc.control(
        target,
        &Setup::get_descriptor(CONFIGURATION, 0, 0, u16::try_from(total).unwrap_or(9)),
        Data::In(&mut config[..total]),
    )?;
    let value = Configuration::parse(&config[..got]).map_or(1, |c| c.value);
    let headset = uac::Headset::parse(&config[..got]);
    let Some((control, Some(microphone), Some(earpiece))) =
        headset.map(|h| (h.control, h.microphone, h.earpiece))
    else {
        writeln!(uart, "call-bridge: the host port's device is not a headset").ok();
        return Ok(None);
    };
    hc.control(target, &Setup::set_configuration(value), Data::None)?;
    writeln!(
        uart,
        "call-bridge: earphones: microphone {} channels, earpiece {} channels, {} bits",
        microphone.channels, earpiece.channels, earpiece.bits
    )
    .ok();
    Ok(Some((control, microphone, earpiece)))
}

/// Set both clocks to [`RATE`], unmute both paths, open both endpoints and
/// select both streaming settings: the microphone's and the earpiece's
/// isochronous endpoints.
fn open_streams<H: Host>(
    hc: &mut H,
    uart: &mut Uart2,
    target: &Target,
    control: u8,
    microphone: &Stream,
    earpiece: &Stream,
) -> Result<(usize, usize), Error> {
    for stream in [microphone, earpiece] {
        hc.control(
            target,
            &setup(uac::set_sample_rate(control, stream.clock), 4),
            Data::Out(&RATE.to_le_bytes()),
        )?;
        if let Some(unit) = stream.feature_unit {
            hc.control(
                target,
                &setup(uac::set_mute(control, unit), 1),
                Data::Out(&[0]),
            )?;
        }
    }
    let mic = hc.open_iso(target, &endpoint(microphone), true)?;
    let ear = hc.open_iso(target, &endpoint(earpiece), false)?;
    for stream in [microphone, earpiece] {
        hc.control(
            target,
            &setup(uac::set_interface(stream.interface, stream.alternate), 0),
            Data::None,
        )?;
    }
    writeln!(uart, "call-bridge: earphones streaming at {RATE} Hz").ok();
    Ok((mic, ear))
}

fn endpoint(stream: &Stream) -> Endpoint {
    Endpoint {
        number: stream.endpoint & 0x0F,
        max_packet: stream.max_packet,
        interval: stream.interval,
    }
}

fn setup(r: uac::Request, length: u16) -> Setup {
    Setup {
        request_type: r.request_type,
        request: r.request,
        value: r.value,
        index: r.index,
        length,
    }
}

/// Leaves the bus and goes back to the loader: for the PC, which asked
/// for it (`usb::hand_back`), as a program the PC sent, so that it waits
/// for the PC; or to boot a slot, as after an update.
fn leave(
    phone: &mut Device<Dwc3, DmaArea, DeviceTimer>,
    headset: &mut Headset,
    boot_slot: bool,
    finish: impl FnOnce(),
) -> ! {
    let mut uart = Uart2::steal();
    // A request's status stage.
    let until = timer::now_us() + HAND_BACK_US;
    while timer::now_us() < until {
        phone.on_interrupt(headset).ok();
    }
    if let Err(e) = phone.stop() {
        writeln!(uart, "call-bridge: stopping the phone's side: {e:?}").ok();
    }
    finish();
    loader::set_slot_boot(boot_slot);
    end();
}

/// Installs the card's update, if there is one: whether to boot it now.
fn install_update(card: &mut Card<sdmmc::Host>, rec: &mut Recorder, log: &mut impl Write) -> bool {
    // Read through the symbols, so that they stay in the program for
    // `rockchip-run --update` to find.
    #[allow(unsafe_code)]
    // SAFETY: plain statics, never written.
    let (name, version) = unsafe {
        (
            core::ptr::read_volatile(&raw const UPDATE_PRODUCT),
            core::ptr::read_volatile(&raw const UPDATE_VERSION),
        )
    };
    let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    let product = updates::Product {
        name: &UPDATE_PRODUCT[..len],
        keys: UPDATE_KEYS,
        version,
        slot: slots::booted_from(),
    };
    let mut buf = [0; 16 * 1024];
    match updates::install(card, rec, &product, &mut buf, wdt::feed) {
        Ok(Outcome::None) => false,
        Ok(Outcome::Refused(why)) => {
            writeln!(log, "call-bridge: {} refused: {why:?}", updates::FILE).ok();
            false
        }
        Ok(Outcome::Installed { version, slot }) => {
            writeln!(
                log,
                "call-bridge: installed {}.{}.{} in slot {slot}; booting it",
                version >> 48,
                (version >> 32) & 0xFFFF,
                version & 0xFFFF_FFFF
            )
            .ok();
            true
        }
        Err(e) => {
            writeln!(
                log,
                "call-bridge: installing {} failed: {e:?}",
                updates::FILE
            )
            .ok();
            false
        }
    }
}

/// A decimal number, at compile time.
const fn decimal(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut n = 0;
    let mut i = 0;
    while i < bytes.len() {
        n = n * 10 + (bytes[i] - b'0') as u64;
        i += 1;
    }
    n
}

fn fail(uart: &mut Uart2, why: &str) -> ! {
    writeln!(uart, "call-bridge: failed: {why}").ok();
    end();
}

fn end() -> ! {
    Uart2::steal().flush();
    loader::exit();
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    end();
}
