//! Milestone 6: boots the AIC8800D80's firmware (as `dram-aic-boot`) and
//! starts an open access point, `rockchip-hal` on channel 11, the way Linux's
//! `aic8800_fdrv` starts one for hostapd. Then it listens for two minutes,
//! answering authentication and association requests as hostapd would for
//! an open network: the station is added to the firmware and its port
//! opened. Built with `AP_PASSPHRASE` set, the network is WPA2-Personal
//! instead, and the port opens after the four-way handshake. Then it leases
//! the phone 192.168.4.2 over DHCP and answers ARP and ping for its own
//! 192.168.4.1. Ends with `wifi-ap: ...`.
//!
//! Needs the firmware files: `sh scripts/fetch-aic-firmware.sh`, then
//! `cargo run --release --features aic-firmware --bin dram-wifi-ap`.

#![no_std]
#![no_main]

use core::fmt::Write;
use rockchip_hal::{
    aic8800::{
        self, Aic8800, Packet,
        boot::{self, Firmware},
        wifi,
    },
    gpio::Pin,
    grf, mmu, net,
    rng::Trng,
    sdio::Card,
    sdmmc::Host,
    timer,
    uart::{CONSOLE_BAUD, Uart2},
    wpa::{self, Authenticator},
};

rockchip_hal::entry!(main);

/// `WL_REG_ON`, the module's power enable: `GPIO0_C0`, high for on.
const WL_REG_ON: Pin = Pin::new(0, 16);

/// The network's name.
const SSID: &[u8] = b"rockchip-hal";
/// Channel 11, 2462 MHz: the quietest of 1, 6 and 11 at the bench.
const CHANNEL: u8 = 11;
/// The board's address on the network.
const IP: [u8; 4] = [192, 168, 4, 1];
/// The address it leases to a phone.
const LEASE: [u8; 4] = [192, 168, 4, 2];

/// The WPA2 passphrase, from `AP_PASSPHRASE` at build time; without it the
/// network is open. Kept out of the source, which is public.
const PASSPHRASE: Option<&str> = option_env!("AP_PASSPHRASE");

/// How long to listen once the access point is up.
const LISTEN_US: u64 = 120_000_000;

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
    // Caches on: DRAM works, since the blob set it up before this ran.
    mmu::enable(true);
    let mut uart = Uart2::new(CONSOLE_BAUD);
    writeln!(uart, "\nrockchip-hal {} wifi-ap", env!("FIRMWARE_VERSION")).ok();

    // Power the module off and on (see sdio-id).
    grf::wifi_reg_on();
    WL_REG_ON.set_output(false);
    timer::delay_us(50_000);
    WL_REG_ON.set_output(true);
    timer::delay_us(100_000);
    grf::on_board_antenna();

    let mut host = Host::sdmmc1();
    if let Err(e) = run(&mut host, &mut uart) {
        writeln!(uart, "wifi-ap: failed: {e:?}").ok();
    }
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}

fn run(host: &mut Host, uart: &mut Uart2) -> Result<(), boot::BootError> {
    let chip = |name| move |e| boot::BootError::Chip(name, e);
    host.init()
        .map_err(|e| boot::BootError::Chip("host init", aic8800::Error::Sdio(e.into())))?;
    let card = Card::init(host).map_err(|e| chip("card init")(e.into()))?;
    // Room for the largest read the chip offers, 0x70 blocks.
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
        "firmware started in {} ms; status {status:#010x}",
        (timer::now_us() - start) / 1000
    )
    .ok();

    // Wake it as Linux's Wi-Fi driver does on taking over.
    aic.card()
        .write_byte(1, 0x02, 0x11)
        .map_err(|e| chip("wake")(e.into()))?;
    timer::delay_us(5_000);

    let (vif, mac) = wifi::start_interface(&mut aic, wifi::Role::AccessPoint, |_| {})
        .map_err(|(step, e)| boot::BootError::Chip(step, e))?;
    writeln!(uart, "AP interface {vif}, MAC {mac:02x?}").ok();
    aic.request(
        wifi::id::MM_SET_COEX_REQ,
        wifi::task::MM,
        &wifi::coex(),
        wifi::cfm(wifi::id::MM_SET_COEX_REQ),
    )
    .map_err(chip("coexistence"))?;
    aic.request(
        wifi::id::MM_SET_FILTER_REQ,
        wifi::task::MM,
        &wifi::ap_filter(),
        wifi::cfm(wifi::id::MM_SET_FILTER_REQ),
    )
    .map_err(chip("filter"))?;

    let Some((security, capability)) = start_network(&mut aic, uart, vif, mac)? else {
        return Ok(());
    };
    writeln!(
        uart,
        "wifi-ap: up as {} on channel {CHANNEL}, {}, {} ms after start",
        core::str::from_utf8(SSID).unwrap_or("?"),
        if security.is_some() { "WPA2" } else { "open" },
        (timer::now_us() - start) / 1000
    )
    .ok();

    let mut seen = Seen {
        security,
        capability,
        ..Seen::default()
    };
    let listen = timer::now_us();
    let mut report = listen;
    while timer::now_us() - listen < LISTEN_US {
        // A quiet second is no error: the firmware beacons by itself.
        match aic.poll(1_000_000, |packet| seen.take(uart, packet)) {
            Ok(()) | Err(aic8800::Error::Timeout) => {}
            Err(e) => return Err(chip("listen")(e)),
        }
        seen.answer(uart, &mut aic, vif, mac)
            .map_err(chip("answer"))?;
        seen.resend_message1(uart, &mut aic, vif, mac)
            .map_err(chip("handshake"))?;
        if timer::now_us() - report >= 10_000_000 {
            report = timer::now_us();
            seen.report(uart, (report - listen) / 1_000_000);
        }
    }
    seen.report(uart, LISTEN_US / 1_000_000);
    writeln!(uart, "wifi-ap: done").ok();
    Ok(())
}

/// The PMK and the group key of a WPA2 network; `None` when it is open.
type Security = Option<([u8; 32], [u8; 16])>;

/// Starts the network: the beacon, AP start, and on WPA2 the PMK and the
/// group key. Returns them and the capabilities the beacon advertises, or
/// `None` if the firmware refused to start.
fn start_network(
    aic: &mut Aic8800<'_, '_>,
    uart: &mut Uart2,
    vif: u8,
    mac: [u8; 6],
) -> Result<Option<(Security, u16)>, boot::BootError> {
    let chip = |name| move |e| boot::BootError::Chip(name, e);
    // WPA2: the PMK once (4096 rounds of HMAC-SHA1), and a group key.
    let security = PASSPHRASE.map(|pass| {
        let t = timer::now_us();
        let pmk = wpa::pmk(pass.as_bytes(), SSID);
        writeln!(
            uart,
            "WPA2 PMK derived in {} ms",
            (timer::now_us() - t) / 1000
        )
        .ok();
        let mut gtk = [0; 16];
        gtk.copy_from_slice(&random::<32>(b"group key")[..16]);
        (pmk, gtk)
    });
    let rsn = security.map(|_| &wpa::RSN_ELEMENT[..]);
    let beacon = wifi::beacon(SSID, CHANNEL, mac, rsn);
    aic.request(
        wifi::id::APM_SET_BEACON_IE_REQ,
        wifi::task::APM,
        &wifi::set_beacon(vif, &beacon),
        wifi::cfm(wifi::id::APM_SET_BEACON_IE_REQ),
    )
    .map_err(chip("beacon"))?;
    let cfm = aic
        .request(
            wifi::id::APM_START_REQ,
            wifi::task::APM,
            &wifi::apm_start(vif, CHANNEL, &beacon),
            wifi::cfm(wifi::id::APM_START_REQ),
        )
        .map_err(chip("AP start"))?;
    let b = |i: usize| cfm.get(i).copied().unwrap_or(0xFF);
    writeln!(
        uart,
        "AP start: status {}, interface {}, channel context {}, broadcast station {}",
        b(0),
        b(1),
        b(2),
        b(3)
    )
    .ok();
    if b(0) != 0 {
        writeln!(uart, "wifi-ap: failed: AP start status {}", b(0)).ok();
        return Ok(None);
    }
    if let Some((_, gtk)) = security {
        let cfm = aic
            .request(
                wifi::id::MM_KEY_ADD_REQ,
                wifi::task::MM,
                &wifi::key_add(vif, None, 1, &gtk),
                wifi::cfm(wifi::id::MM_KEY_ADD_REQ),
            )
            .map_err(chip("group key"))?;
        writeln!(
            uart,
            "group key installed: status {}",
            cfm.first().copied().unwrap_or(0xFF)
        )
        .ok();
    }
    Ok(Some((security, beacon.capability())))
}

/// Frames and messages that came in while listening.
#[derive(Default)]
struct Seen {
    probes: u32,
    auths: u32,
    assocs: u32,
    data: u32,
    other_frames: u32,
    messages: u32,
    /// Requests to answer once the read is done, as it holds the chip.
    pending: [Option<Request>; 4],
    /// The station's index in the firmware, once added.
    sta: Option<u8>,
    /// The PMK and group key, on a WPA2 network.
    security: Security,
    /// The capabilities the beacon advertises.
    capability: u16,
    /// The station's handshake, on a WPA2 network.
    handshake: Option<Handshake>,
    /// Whether the station's port is open for data.
    port_open: bool,
}

/// A station's handshake in progress, with what message 1 needs resending.
struct Handshake {
    auth: Authenticator,
    station: [u8; 6],
    sent_at: u64,
    tries: u32,
}

/// A request frame kept for its answer.
#[derive(Clone, Copy)]
struct Request {
    bytes: [u8; 600],
    len: usize,
}

impl Seen {
    fn take(&mut self, uart: &mut Uart2, packet: Packet<'_>) {
        match packet {
            Packet::Data(_, frame) => {
                let fc = frame.first().copied().unwrap_or(0);
                let from = wifi::frame_source(frame).unwrap_or(&[]);
                let (count, name, answer) = match fc {
                    0x40 => (&mut self.probes, "probe request", false),
                    0xB0 => (&mut self.auths, "authentication", true),
                    0x00 => (&mut self.assocs, "association request", true),
                    f if f & 0x0C == 0x08 => (&mut self.data, "data", true),
                    _ => (&mut self.other_frames, "frame", false),
                };
                *count += 1;
                if fc & 0x0C == 0x08 && *count <= 3 {
                    let n = frame.len().min(48);
                    writeln!(uart, "  data bytes: {:02x?}", &frame[..n]).ok();
                }
                if *count <= 6 {
                    writeln!(
                        uart,
                        "  {name} (fc {fc:02x}) from {from:02x?}, {} bytes",
                        frame.len()
                    )
                    .ok();
                }
                if answer {
                    let len = frame.len().min(600);
                    let mut bytes = [0; 600];
                    bytes[..len].copy_from_slice(&frame[..len]);
                    if let Some(slot) = self.pending.iter_mut().find(|p| p.is_none()) {
                        *slot = Some(Request { bytes, len });
                    }
                }
            }
            Packet::Message(id, params) => {
                self.messages += 1;
                if self.messages <= 10 {
                    writeln!(uart, "  message {id:#06x}, {} bytes", params.len()).ok();
                }
            }
            Packet::Other(kind, bytes) => {
                writeln!(uart, "  packet type {kind:#04x}, {} bytes", bytes.len()).ok();
            }
        }
    }

    /// Answers the requests kept: authentication with success, association
    /// with success and association id 1.
    fn answer(
        &mut self,
        uart: &mut Uart2,
        aic: &mut Aic8800<'_, '_>,
        vif: u8,
        bssid: [u8; 6],
    ) -> Result<(), aic8800::Error> {
        let mut out = [0; 600];
        let responder = net::Responder {
            mac: bssid,
            ip: IP,
            lease: LEASE,
        };
        for i in 0..self.pending.len() {
            let Some(req) = self.pending[i].take() else {
                continue;
            };
            let req = &req.bytes[..req.len];
            let sent = if let Some(f) = wifi::auth_response(req, bssid) {
                aic.send_frame(vif, 0xFF, &f)?;
                "authentication response"
            } else if let Some(f) = wifi::assoc_response(req, bssid, self.capability, 1) {
                self.associate(uart, aic, vif, bssid, req, &f)?
            } else if let Some((_, src, wpa::EAPOL, payload)) = wifi::data_to_ethernet(req) {
                match self.eapol(uart, aic, vif, bssid, src, payload)? {
                    Some(sent) => sent,
                    None => continue,
                }
            } else if let Some((_, src, ethertype, payload)) = wifi::data_to_ethernet(req) {
                if !self.port_open {
                    continue;
                }
                let (Some(sta), Some(reply)) = (
                    self.sta,
                    responder.respond(src, ethertype, payload, &mut out),
                ) else {
                    continue;
                };
                aic.send_data(
                    vif,
                    sta,
                    reply.dest,
                    bssid,
                    reply.ethertype,
                    &out[..reply.len],
                )?;
                reply.what
            } else {
                "nothing (not open-system)"
            };
            writeln!(uart, "  sent {sent}").ok();
        }
        Ok(())
    }

    /// Adds the station that sent association request `req`, answers it
    /// with `response`, then opens its port or, on WPA2, starts the
    /// handshake. Returns what was sent.
    fn associate(
        &mut self,
        uart: &mut Uart2,
        aic: &mut Aic8800<'_, '_>,
        vif: u8,
        bssid: [u8; 6],
        req: &[u8],
        response: &[u8],
    ) -> Result<&'static str, aic8800::Error> {
        let mut out = [0; 128];
        // As hostapd: the station first, then the answer, then its
        // port open; on WPA2, the handshake opens it.
        let from = wifi::frame_source(req).unwrap_or(&[0; 6]);
        let rates = wifi::assoc_rates(req);
        let cfm = aic.request(
            wifi::id::ME_STA_ADD_REQ,
            wifi::task::ME,
            &wifi::sta_add(from, &rates, 1, vif),
            wifi::cfm(wifi::id::ME_STA_ADD_REQ),
        )?;
        let (sta, status) = (
            cfm.first().copied().unwrap_or(0xFF),
            cfm.get(1).copied().unwrap_or(0xFF),
        );
        writeln!(
            uart,
            "  station added: index {sta}, status {status}, {} rates",
            rates[0]
        )
        .ok();
        self.sta = Some(sta);
        aic.send_frame(vif, sta, response)?;
        let sent = if let Some((pmk, gtk)) = self.security {
            let mut station = [0; 6];
            station.copy_from_slice(&from[..6]);
            let mut auth = Authenticator::new(pmk, bssid, station, random(b"nonce"), gtk);
            let len = auth.message1(&mut out);
            aic.send_data(vif, sta, station, bssid, wpa::EAPOL, &out[..len])?;
            self.handshake = Some(Handshake {
                auth,
                station,
                sent_at: timer::now_us(),
                tries: 1,
            });
            "association response, handshake message 1"
        } else {
            self.open_port(aic, sta)?;
            "association response, port open"
        };
        Ok(sent)
    }

    /// Takes the station's EAPOL frame `payload` from `src` through the
    /// handshake: message 2 gets message 3, message 4 installs the key and
    /// opens the port. Returns what was sent, or `None` if nothing was.
    fn eapol(
        &mut self,
        uart: &mut Uart2,
        aic: &mut Aic8800<'_, '_>,
        vif: u8,
        bssid: [u8; 6],
        src: [u8; 6],
        payload: &[u8],
    ) -> Result<Option<&'static str>, aic8800::Error> {
        let mut out = [0; 256];
        let (Some(sta), Some(h)) = (self.sta, self.handshake.as_mut()) else {
            return Ok(None);
        };
        if src != h.station {
            return Ok(None);
        }
        let sent = if h.auth.awaiting_message2() {
            match h.auth.on_message2(payload, &mut out) {
                Ok(len) => {
                    aic.send_data(vif, sta, src, bssid, wpa::EAPOL, &out[..len])?;
                    "handshake message 3"
                }
                Err(e) => {
                    writeln!(uart, "  message 2 refused: {e:?}").ok();
                    return Ok(None);
                }
            }
        } else {
            match h.auth.on_message4(payload) {
                Ok(tk) => {
                    let cfm = aic.request(
                        wifi::id::MM_KEY_ADD_REQ,
                        wifi::task::MM,
                        &wifi::key_add(vif, Some(sta), 0, &tk),
                        wifi::cfm(wifi::id::MM_KEY_ADD_REQ),
                    )?;
                    writeln!(
                        uart,
                        "  pairwise key installed: status {}",
                        cfm.first().copied().unwrap_or(0xFF)
                    )
                    .ok();
                    self.open_port(aic, sta)?;
                    writeln!(uart, "wifi-ap: station joined with WPA2").ok();
                    "nothing (handshake done, port open)"
                }
                Err(e) => {
                    writeln!(uart, "  message 4 refused: {e:?}").ok();
                    return Ok(None);
                }
            }
        };
        Ok(Some(sent))
    }

    /// Opens station `sta`'s port for data.
    fn open_port(&mut self, aic: &mut Aic8800<'_, '_>, sta: u8) -> Result<(), aic8800::Error> {
        aic.request(
            wifi::id::ME_SET_CONTROL_PORT_REQ,
            wifi::task::ME,
            &wifi::open_control_port(sta),
            wifi::cfm(wifi::id::ME_SET_CONTROL_PORT_REQ),
        )?;
        self.port_open = true;
        Ok(())
    }

    /// Sends message 1 again if message 2 has not come within a second,
    /// up to four times in all, as hostapd does.
    fn resend_message1(
        &mut self,
        uart: &mut Uart2,
        aic: &mut Aic8800<'_, '_>,
        vif: u8,
        bssid: [u8; 6],
    ) -> Result<(), aic8800::Error> {
        let (Some(sta), Some(h)) = (self.sta, self.handshake.as_mut()) else {
            return Ok(());
        };
        if !h.auth.awaiting_message2() || h.tries >= 4 || timer::now_us() - h.sent_at < 1_000_000 {
            return Ok(());
        }
        let mut out = [0; 128];
        let len = h.auth.message1(&mut out);
        aic.send_data(vif, sta, h.station, bssid, wpa::EAPOL, &out[..len])?;
        h.sent_at = timer::now_us();
        h.tries += 1;
        writeln!(uart, "  resent handshake message 1 (try {})", h.tries).ok();
        Ok(())
    }

    fn report(&self, uart: &mut Uart2, secs: u64) {
        writeln!(
            uart,
            "{secs:4} s: {} probe requests, {} authentications, {} association requests, {} data, {} other frames, {} messages",
            self.probes, self.auths, self.assocs, self.data, self.other_frames, self.messages
        )
        .ok();
    }
}

/// `N` bytes for a nonce or key: 256 bits from the TRNG and the timer's
/// count, mixed with `label` through PBKDF2-HMAC-SHA1.
///
/// The RK3566's TRNG is biased (see `docs/manual-tests.md`), so its output
/// only seeds the hash; if it fails, the timer alone does, which is not
/// secure.
fn random<const N: usize>(label: &[u8]) -> [u8; N] {
    let mut seed = [0; 40];
    seed[..8].copy_from_slice(&timer::now_us().to_le_bytes());
    if let Ok(bits) = Trng::new().generate() {
        seed[8..].copy_from_slice(&bits);
    }
    let mixed = wpa::pmk(&seed, label);
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = mixed[i % 32] ^ u8::try_from(i / 32).unwrap_or(0);
    }
    out
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    let mut uart = Uart2::steal();
    writeln!(uart, "\npanic: {info}").ok();
    // Back to the resident loader, if there is one.
    Uart2::steal().flush();
    rockchip_hal::loader::exit();
}
