//! The running firmware's Wi-Fi messages: what Linux's `aic8800_fdrv`
//! sends for a D80 from start-up to a first scan as a station on 2.4 GHz,
//! and to an open access point's first beacon.
//!
//! The parameter structures are the driver's C structs with natural
//! alignment, little-endian; the byte offsets below come from them.
//! Some of what Linux sends is left out as not needed to scan: the TX power
//! tables (`MM_SET_TXPWR_IDX_LVL`), Bluetooth coexistence (`MM_SET_COEX`),
//! and the VHT and HE capabilities in `ME_CONFIG` (only HT is offered).

use super::{Aic8800, Error};

/// Message tasks.
pub mod task {
    /// MAC management.
    pub const MM: u16 = 0;
    /// Scanning.
    pub const SCANU: u16 = 4;
    /// Management entity.
    pub const ME: u16 = 5;
    /// Access point management.
    pub const APM: u16 = 7;
}

/// Message ids, as `task << 10 | index`.
pub mod id {
    /// Reset the MAC; no params.
    pub const MM_RESET_REQ: u16 = 0x0000;
    /// Start the MAC (`mm_start_req`).
    pub const MM_START_REQ: u16 = 0x0002;
    /// Install a key for a station or the group (`mm_key_add_req`).
    pub const MM_KEY_ADD_REQ: u16 = 0x0024;
    /// Add an interface (`mm_add_if_req`).
    pub const MM_ADD_IF_REQ: u16 = 0x0006;
    /// Which received frames to pass up (`mm_set_filter_req`).
    pub const MM_SET_FILTER_REQ: u16 = 0x000E;
    /// Per channel during a scan: frequency u16, noise dBm i8, then time on
    /// the channel and time it was busy, ms, u32 at bytes 4 and 8.
    pub const MM_CHANNEL_SURVEY_IND: u16 = 0x004F;
    /// Bluetooth coexistence (`mm_set_coex_req`).
    pub const MM_SET_COEX_REQ: u16 = 0x0065;
    /// TX power levels per rate (`mm_set_txpwr_lvl_req`).
    pub const MM_SET_TXPWR_IDX_LVL_REQ: u16 = 0x0077;
    /// RF calibration (`mm_set_rf_calib_req`).
    pub const MM_SET_RF_CALIB_REQ: u16 = 0x0069;
    /// Read the MAC address from efuse.
    pub const MM_GET_MAC_ADDR_REQ: u16 = 0x0073;
    /// Tell the firmware the host stack starts.
    pub const MM_SET_STACK_START_REQ: u16 = 0x007B;
    /// Ask for the firmware's version string.
    pub const MM_GET_FW_VERSION_REQ: u16 = 0x0080;
    /// Scan start (`scanu_start_req`); answered first by
    /// [`SCANU_START_CFM_ADDTIONAL`], results come as [`SCANU_RESULT_IND`],
    /// the end as [`SCANU_START_CFM`].
    pub const SCANU_START_REQ: u16 = 0x1000;
    /// The end of a scan: vif, status, number of results.
    pub const SCANU_START_CFM: u16 = 0x1001;
    /// One scan result: a beacon or probe response with its channel and
    /// signal.
    pub const SCANU_RESULT_IND: u16 = 0x1004;
    /// The immediate reply to [`SCANU_START_REQ`] (spelled as in Linux).
    pub const SCANU_START_CFM_ADDTIONAL: u16 = 0x1009;
    /// Station capabilities (`me_config_req`).
    pub const ME_CONFIG_REQ: u16 = 0x1400;
    /// The channels to use (`me_chan_config_req`).
    pub const ME_CHAN_CONFIG_REQ: u16 = 0x1402;
    /// Open or close a station's port for data (`me_set_control_port_req`).
    pub const ME_SET_CONTROL_PORT_REQ: u16 = 0x1404;
    /// Tell the firmware about a station that associated with an access
    /// point (`me_sta_add_req`); the confirm carries its index and status.
    pub const ME_STA_ADD_REQ: u16 = 0x1407;
    /// Start an access point (`apm_start_req`); the confirm carries status,
    /// interface, channel context and broadcast station indices.
    pub const APM_START_REQ: u16 = 0x1C00;
    /// The beacon template, whole (`apm_set_bcn_ie_req`): over SDIO it
    /// takes the place of `apm_start_req`'s host-memory beacon address.
    pub const APM_SET_BEACON_IE_REQ: u16 = 0x1C08;
}

/// An interface's role, `mm_add_if_req`'s type (`mac_vif_type`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A station, which scans and joins networks.
    Station = 0,
    /// An access point, which sends beacons.
    AccessPoint = 2,
}

/// The 2.4 GHz channels 1-13: 2412 to 2472 MHz.
const CHANNELS: core::ops::RangeInclusive<u16> = 1..=13;

/// The transmit power Linux allows on each channel (its world domain), dBm.
const TX_POWER: u8 = 20;

/// The confirm of request `id` (its id + 1).
#[must_use]
pub const fn cfm(id: u16) -> u16 {
    id + 1
}

/// Writes a 2.4 GHz `mac_chan_def` (6 bytes: frequency, band 0, flags 0,
/// power) for channel `n` to `out`.
fn chan_def(out: &mut [u8], n: u16) {
    out[..2].copy_from_slice(&(2407 + 5 * n).to_le_bytes());
    out[2] = 0;
    out[3] = 0;
    out[4] = TX_POWER;
}

/// `MM_SET_STACK_START_REQ`: stack start 1, efuse invalid, vendor info
/// bit 5 (as Linux), no trace redirection.
#[must_use]
pub fn stack_start() -> [u8; 4] {
    [1, 0, 0x20, 0]
}

/// `MM_SET_RF_CALIB_REQ` with Linux's D80 values: calibrations for both
/// bands, its alpha parameter, no Bluetooth calibration, crystal trim off.
#[must_use]
pub fn rf_calib() -> [u8; 24] {
    let mut p = [0; 24];
    for (i, w) in [0x0F8F, 0x0F0F, 0x0C34_C008, 0, 0x0026_4203]
        .into_iter()
        .enumerate()
    {
        p[4 * i..4 * i + 4].copy_from_slice(&u32::to_le_bytes(w));
    }
    p
}

/// `MM_SET_TXPWR_IDX_LVL_REQ` with the levels in Radxa's
/// `aic_userconfig_8800d80.txt`, in the driver's v3 layout: enable, then
/// dBm per rate for 2.4 GHz 11b/g (12), 11n/ac (10), 11ax (12), and 5 GHz
/// 11a (12, the first 4 unused: `0x80`), 11n/ac (10), 11ax (12). The
/// message is the size of the driver's largest variant, 95 bytes.
#[must_use]
pub fn txpwr_idx_lvl() -> [u8; 95] {
    let mut p = [0; 95];
    p[0] = 1;
    let tables: [&[u8]; 6] = [
        &[18, 18, 18, 18, 18, 18, 18, 18, 16, 16, 15, 15],
        &[18, 18, 18, 18, 16, 16, 15, 15, 14, 14],
        &[18, 18, 18, 18, 16, 16, 15, 15, 14, 14, 13, 13],
        &[0x80, 0x80, 0x80, 0x80, 18, 18, 18, 18, 16, 16, 15, 15],
        &[18, 18, 18, 18, 16, 16, 15, 15, 14, 14],
        &[18, 18, 18, 18, 16, 16, 14, 14, 13, 13, 12, 12],
    ];
    let mut at = 1;
    for t in tables {
        p[at..at + t.len()].copy_from_slice(t);
        at += t.len();
    }
    p
}

/// `MM_SET_COEX_REQ` as Linux sends it: Bluetooth on, coexistence null
/// frames on, null-CTS on, no periodic timer or time slots.
#[must_use]
pub fn coex() -> [u8; 16] {
    let mut p = [0; 16];
    p[0] = 1;
    p[2] = 1;
    p
}

/// `ME_CONFIG_REQ`: HT only (20/40 MHz, short guard intervals, MCS 0-7 and
/// 32), A-MPDU up to 64 KiB, TX lifetime 1000, power save off.
#[must_use]
pub fn me_config() -> [u8; 112] {
    let mut p = [0; 112];
    // ht_cap: capability info, A-MPDU parameters, the MCS set.
    p[..2].copy_from_slice(&0x0963u16.to_le_bytes());
    p[2] = 0x1F;
    p[3] = 0xFF; // MCS 0-7
    p[3 + 4] = 0x01; // MCS 32
    p[3 + 10..3 + 12].copy_from_slice(&150u16.to_le_bytes());
    p[3 + 12] = 0x01; // TX MCS set defined
    p[100..102].copy_from_slice(&1000u16.to_le_bytes()); // tx_lft
    p[102] = 1; // phy_bw_max: 40 MHz
    p[103] = 1; // ht_supp
    // vht_supp, he_supp, he_ul_on, ps_on 0; ant_div_on 1, dpsm 0.
    p[108] = 1;
    p
}

/// `ME_CHAN_CONFIG_REQ`: 2.4 GHz channels 1-13, no 5 GHz.
#[must_use]
pub fn me_chan_config() -> [u8; 254] {
    let mut p = [0; 254];
    for n in CHANNELS {
        let at = 6 * usize::from(n - 1);
        chan_def(&mut p[at..at + 6], n);
    }
    p[252] = 13;
    p
}

/// `MM_START_REQ`: PHY configuration all zero (as Linux sends it), U-APSD
/// timeout 300, low-power clock accuracy 20 ppm.
#[must_use]
pub fn mm_start() -> [u8; 72] {
    let mut p = [0; 72];
    p[64..68].copy_from_slice(&300u32.to_le_bytes());
    p[68..70].copy_from_slice(&20u16.to_le_bytes());
    p
}

/// `MM_ADD_IF_REQ` for an interface in `role` with address `mac`.
#[must_use]
pub fn add_interface(role: Role, mac: [u8; 6]) -> [u8; 10] {
    let mut p = [0; 10];
    p[0] = role as u8;
    p[2..8].copy_from_slice(&mac);
    p
}

/// `MM_SET_FILTER_REQ`: the receive filter Linux's `configure_filter` sets
/// for an access point.
#[must_use]
pub const fn ap_filter() -> [u8; 4] {
    0x1502_868Cu32.to_le_bytes()
}

/// A beacon template, built by [`beacon`].
pub struct Beacon {
    bytes: [u8; BEACON_MAX],
    len: u16,
    tim_offset: u16,
    protected: bool,
}

impl Beacon {
    /// The frame.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    /// The capabilities it advertises, which association responses repeat:
    /// ESS and short preamble, and privacy when the network is protected.
    #[must_use]
    pub fn capability(&self) -> u16 {
        if self.protected { 0x0031 } else { 0x0021 }
    }
}

/// The longest beacon [`beacon`] builds.
const BEACON_MAX: usize = 128;

/// Appends `bytes` to the beacon being built in `b`, of length `n`.
fn put(b: &mut [u8; BEACON_MAX], n: &mut u16, bytes: &[u8]) {
    let at = usize::from(*n);
    b[at..at + bytes.len()].copy_from_slice(bytes);
    *n += u16::try_from(bytes.len()).unwrap_or(0);
}

/// The length of the TIM element [`beacon`] writes.
const TIM_LEN: u8 = 6;
/// The beacon interval, time units of 1.024 ms.
const BEACON_INTERVAL: u16 = 100;

/// The beacon of network `ssid` (up to 32 bytes) on 2.4 GHz `channel`,
/// from `mac`: the capabilities, the 802.11b and g rates, the channel, a TIM
/// with DTIM period 1 (which the firmware updates), then `rsn`, the RSN
/// element, if the network is protected (up to 40 bytes).
#[must_use]
pub fn beacon(ssid: &[u8], channel: u8, mac: [u8; 6], rsn: Option<&[u8]>) -> Beacon {
    let ssid = &ssid[..ssid.len().min(32)];
    let ssid_len = u8::try_from(ssid.len()).unwrap_or(32);
    let rsn = rsn.map(|r| &r[..r.len().min(40)]);
    let capability: u16 = if rsn.is_some() { 0x0031 } else { 0x0021 };
    let mut b = [0; BEACON_MAX];
    let mut n = 0;
    // Frame control (beacon), duration; to everyone, from and BSSID `mac`;
    // sequence control; the timestamp the firmware fills in.
    put(&mut b, &mut n, &[0x80, 0, 0, 0]);
    put(&mut b, &mut n, &[0xFF; 6]);
    put(&mut b, &mut n, &mac);
    put(&mut b, &mut n, &mac);
    put(&mut b, &mut n, &[0; 2 + 8]);
    put(&mut b, &mut n, &BEACON_INTERVAL.to_le_bytes());
    put(&mut b, &mut n, &capability.to_le_bytes());
    put(&mut b, &mut n, &[0, ssid_len]);
    put(&mut b, &mut n, ssid);
    // Supported rates, 1, 2, 5.5 and 11 Mbit/s basic.
    put(
        &mut b,
        &mut n,
        &[1, 8, 0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24],
    );
    put(&mut b, &mut n, &[3, 1, channel]);
    let tim_offset = n;
    put(&mut b, &mut n, &[5, TIM_LEN - 2, 0, 1, 0, 0]);
    if let Some(rsn) = rsn {
        put(&mut b, &mut n, rsn);
    }
    Beacon {
        bytes: b,
        len: n,
        tim_offset,
        protected: rsn.is_some(),
    }
}

/// The 24-byte header of a management frame of subtype `fc` (the first
/// byte of frame control) to `to`, from and BSSID `bssid`.
fn mgmt_header(fc: u8, to: &[u8], bssid: [u8; 6]) -> [u8; 24] {
    let mut h = [0; 24];
    h[0] = fc;
    h[4..10].copy_from_slice(&to[..6]);
    h[10..16].copy_from_slice(&bssid);
    h[16..22].copy_from_slice(&bssid);
    h
}

/// The sender of management frame `frame`, if it is long enough.
#[must_use]
pub fn frame_source(frame: &[u8]) -> Option<&[u8]> {
    frame.get(10..16)
}

/// The answer to open-system authentication request `request` (algorithm
/// 0, sequence 1): sequence 2, success. `None` for any other request.
#[must_use]
pub fn auth_response(request: &[u8], bssid: [u8; 6]) -> Option<[u8; 30]> {
    let body = request.get(24..30)?;
    if request[0] != 0xB0 || body[..4] != [0, 0, 1, 0] {
        return None;
    }
    let mut f = [0; 30];
    f[..24].copy_from_slice(&mgmt_header(0xB0, frame_source(request)?, bssid));
    f[24..30].copy_from_slice(&[0, 0, 2, 0, 0, 0]);
    Some(f)
}

/// The association response (success) to association request `request`,
/// giving the station association id `aid`: `capability` as in the beacon
/// ([`Beacon::capability`]), and its rates. `None` if `request` is not an
/// association request.
#[must_use]
pub fn assoc_response(
    request: &[u8],
    bssid: [u8; 6],
    capability: u16,
    aid: u16,
) -> Option<[u8; 40]> {
    if request.first() != Some(&0x00) {
        return None;
    }
    let mut f = [0; 40];
    f[..24].copy_from_slice(&mgmt_header(0x10, frame_source(request)?, bssid));
    f[24..26].copy_from_slice(&capability.to_le_bytes());
    // Status 0, then the id with its top two bits set, as 802.11 sends it.
    f[28..30].copy_from_slice(&(aid | 0xC000).to_le_bytes());
    f[30..40].copy_from_slice(&[1, 8, 0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12, 0x18, 0x24]);
    Some(f)
}

/// The LLC/SNAP header that starts a data frame's payload.
const SNAP: [u8; 6] = [0xAA, 0xAA, 3, 0, 0, 0];

/// A received data frame's Ethernet fields: destination, source, type and
/// payload.
pub type Ethernet<'a> = ([u8; 6], [u8; 6], u16, &'a [u8]);

/// The Ethernet fields of data frame `frame`. Handles frames to the access
/// point (to the distribution system) with or without a quality of service
/// field, protected or not, carrying `LLC/SNAP`; `None` for anything else.
#[must_use]
pub fn data_to_ethernet(frame: &[u8]) -> Option<Ethernet<'_>> {
    let (fc, flags) = (*frame.first()?, *frame.get(1)?);
    // Data or QoS data, to the distribution system only.
    if fc & 0x0C != 0x08 || flags & 0x03 != 0x01 {
        return None;
    }
    let mut header = if fc & 0x80 != 0 { 26 } else { 24 };
    let src = frame.get(10..16)?.try_into().ok()?;
    let dest = frame.get(16..22)?.try_into().ok()?;
    // A protected frame, decrypted, may still carry its 8-byte CCMP header.
    if flags & 0x40 != 0 && frame.get(header..header + 6)? != SNAP {
        header += 8;
    }
    let snap = frame.get(header..header + 8)?;
    if snap[..6] != SNAP {
        return None;
    }
    let ethertype = u16::from_be_bytes([snap[6], snap[7]]);
    Some((dest, src, ethertype, &frame[header + 8..]))
}

/// The rates in association request `request` (Supported Rates, then
/// Extended Supported Rates), up to 12, in `ME_STA_ADD_REQ`'s rate set
/// form: the count, then the rates.
#[must_use]
pub fn assoc_rates(request: &[u8]) -> [u8; 13] {
    let mut set = [0; 13];
    let mut n = 0;
    // Capabilities and listen interval come before the elements.
    let mut ies = request.get(28..).unwrap_or(&[]);
    while let [id, len, rest @ ..] = ies {
        let len = usize::from(*len);
        let Some(body) = rest.get(..len) else { break };
        if *id == 1 || *id == 50 {
            for &rate in body {
                if n < 12 {
                    set[1 + n] = rate;
                    n += 1;
                }
            }
        }
        ies = &rest[len..];
    }
    set[0] = u8::try_from(n).unwrap_or(12);
    set
}

/// `ME_STA_ADD_REQ` for a station `mac` with association id `aid` on
/// interface `vif`, legacy rates only (`rates` from [`assoc_rates`]): no
/// HT, VHT or HE capabilities and no quality of service, as the beacon offers none.
/// Offsets: MAC 0, rates 6, HT 20, VHT 52, HE 64, flags 120, id 124,
/// U-APSD 126, max service period 127, opmode 128, interface 129, TDLS 130.
#[must_use]
pub fn sta_add(mac: &[u8], rates: &[u8; 13], aid: u16, vif: u8) -> [u8; 136] {
    let mut p = [0; 136];
    p[..6].copy_from_slice(&mac[..6]);
    p[6..19].copy_from_slice(rates);
    p[124..126].copy_from_slice(&aid.to_le_bytes());
    p[129] = vif;
    p
}

/// `ME_SET_CONTROL_PORT_REQ`: opens station `sta`'s port for data.
#[must_use]
pub const fn open_control_port(sta: u8) -> [u8; 2] {
    [sta, 1]
}

/// `MM_KEY_ADD_REQ` for CCMP key `key` on interface `vif`: the pairwise
/// key of station `sta` (key index 0), or with `sta` `None` the group key
/// at `index`. Offsets: index 0, station 1, key length 4, key 8 (room for
/// 32 bytes), cipher 40, interface 41, SPP 42, pairwise 43.
#[must_use]
pub fn key_add(vif: u8, sta: Option<u8>, index: u8, key: &[u8; 16]) -> [u8; 44] {
    let mut p = [0; 44];
    p[0] = if sta.is_some() { 0 } else { index };
    p[1] = sta.unwrap_or(0xFF);
    p[4] = 16;
    p[8..24].copy_from_slice(key);
    // MAC_CIPHER_CCMP.
    p[40] = 2;
    p[41] = vif;
    p[43] = u8::from(sta.is_some());
    p
}

/// `APM_SET_BEACON_IE_REQ` for interface `vif`.
#[must_use]
pub fn set_beacon(vif: u8, beacon: &Beacon) -> [u8; 516] {
    let bytes = beacon.bytes();
    let mut p = [0; 516];
    p[0] = vif;
    p[2..4].copy_from_slice(&beacon.len.to_le_bytes());
    p[4..4 + bytes.len()].copy_from_slice(bytes);
    p
}

/// `APM_START_REQ` for the network `beacon` describes on interface `vif`, 2.4 GHz
/// `channel`, 20 MHz wide, with `beacon` already sent by [`set_beacon`].
/// Offsets: basic rates 0 (length, then rates), channel 14 (frequency u16,
/// band, flags, power), centre frequencies 20 and 24, width 28, beacon
/// address 32 (unused over SDIO), length 36, TIM offset 38, interval 40,
/// flags 44, control port Ethertype 48 (big-endian, as cfg80211 passes
/// it), TIM length 50, interface 51.
#[must_use]
pub fn apm_start(vif: u8, channel: u8, beacon: &Beacon) -> [u8; 52] {
    let freq = 2407 + 5 * u16::from(channel);
    let mut p = [0; 52];
    p[0] = 4;
    p[1..5].copy_from_slice(&[0x82, 0x84, 0x8B, 0x96]);
    p[14..16].copy_from_slice(&freq.to_le_bytes());
    p[18] = TX_POWER;
    p[20..24].copy_from_slice(&u32::from(freq).to_le_bytes());
    p[36..38].copy_from_slice(&beacon.len.to_le_bytes());
    p[38..40].copy_from_slice(&beacon.tim_offset.to_le_bytes());
    p[40..42].copy_from_slice(&BEACON_INTERVAL.to_le_bytes());
    // A protected network: the host runs the handshake over the control
    // port (`CONTROL_PORT_HOST`) and keys are in use (`WPA_WPA2_IN_USE`).
    if beacon.protected {
        p[44..48].copy_from_slice(&0x0009u32.to_le_bytes());
    }
    p[48..50].copy_from_slice(&0x888Eu16.to_be_bytes());
    p[50] = TIM_LEN;
    p[51] = vif;
    p
}

/// `SCANU_START_REQ`: an active scan of channels 1-13 for any SSID, from
/// interface `vif`, with the firmware's default dwell time.
#[must_use]
pub fn scan_start(vif: u8) -> [u8; 376] {
    let mut p = [0; 376];
    for n in CHANNELS {
        let at = 6 * usize::from(n - 1);
        chan_def(&mut p[at..at + 6], n);
    }
    // One SSID, of length 0: the wildcard.
    p[352..358].fill(0xFF); // BSSID: broadcast
    p[366] = vif;
    p[367] = 13;
    p[368] = 1;
    p
}

/// One scan result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanResult<'a> {
    /// Center frequency, MHz.
    pub freq: u16,
    /// Signal, dBm.
    pub rssi: i8,
    /// The access point's address.
    pub bssid: [u8; 6],
    /// The network name (raw bytes; empty for a hidden network).
    pub ssid: &'a [u8],
}

impl ScanResult<'_> {
    /// The 2.4 GHz channel number, or 0 if the frequency is not one.
    #[must_use]
    pub fn channel(&self) -> u16 {
        match self.freq {
            2484 => 14,
            f @ 2412..=2472 => (f - 2407) / 5,
            _ => 0,
        }
    }
}

/// Parses a `SCANU_RESULT_IND`'s parameters: frame length, frame control,
/// frequency, band, station, interface and RSSI, then from byte 12 the
/// beacon or probe response, whose SSID element is found among the
/// elements after its 36-byte fixed part.
#[must_use]
pub fn scan_result(params: &[u8]) -> Option<ScanResult<'_>> {
    let len = usize::from(u16::from_le_bytes([*params.first()?, *params.get(1)?]));
    let freq = u16::from_le_bytes([*params.get(4)?, *params.get(5)?]);
    let rssi = i8::from_le_bytes([*params.get(9)?]);
    let frame = params.get(12..12 + len)?;
    let bssid = frame.get(16..22)?.try_into().ok()?;
    let mut ies = frame.get(36..)?;
    let mut ssid: &[u8] = &[];
    while let [eid, n, rest @ ..] = ies {
        let n = usize::from(*n);
        let Some(body) = rest.get(..n) else { break };
        if *eid == 0 {
            ssid = body;
            break;
        }
        ies = &rest[n..];
    }
    Some(ScanResult {
        freq,
        rssi,
        bssid,
        ssid,
    })
}

/// Brings the firmware from just started to an interface in `role`, as
/// Linux does: stack start, RF calibration, MAC address, reset,
/// configuration, channels, MAC start, interface. Returns the interface
/// index and the MAC address. `progress` gets a note at each step.
///
/// # Errors
///
/// The chip's, with the step that failed.
pub fn start_interface(
    chip: &mut Aic8800<'_, '_>,
    role: Role,
    mut progress: impl FnMut(&str),
) -> Result<(u8, [u8; 6]), (&'static str, Error)> {
    let mut req = |name: &'static str, id: u16, dest: u16, params: &[u8]| {
        progress(name);
        chip.request(id, dest, params, cfm(id))
            .map(|r| {
                let mut out = [0; 8];
                let n = r.len().min(8);
                out[..n].copy_from_slice(&r[..n]);
                out
            })
            .map_err(|e| (name, e))
    };
    req(
        "stack start",
        id::MM_SET_STACK_START_REQ,
        task::MM,
        &stack_start(),
    )?;
    // Linux's `rwnx_ic_rf_init` for the D80: the power table, then RF
    // calibration, which may measure against it.
    req(
        "TX power",
        id::MM_SET_TXPWR_IDX_LVL_REQ,
        task::MM,
        &txpwr_idx_lvl(),
    )?;
    req(
        "RF calibration",
        id::MM_SET_RF_CALIB_REQ,
        task::MM,
        &rf_calib(),
    )?;
    let mac = req(
        "MAC address",
        id::MM_GET_MAC_ADDR_REQ,
        task::MM,
        &1u32.to_le_bytes(),
    )?;
    let mac: [u8; 6] = mac[..6].try_into().unwrap_or_default();
    req("reset", id::MM_RESET_REQ, task::MM, &[])?;
    req("config", id::ME_CONFIG_REQ, task::ME, &me_config())?;
    req(
        "channels",
        id::ME_CHAN_CONFIG_REQ,
        task::ME,
        &me_chan_config(),
    )?;
    req("start", id::MM_START_REQ, task::MM, &mm_start())?;
    let added = req(
        "add interface",
        id::MM_ADD_IF_REQ,
        task::MM,
        &add_interface(role, mac),
    )?;
    if added[0] != 0 {
        return Err(("add interface", Error::Malformed));
    }
    Ok((added[1], mac))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[test]
    fn open_beacon_has_ssid_rates_channel_then_tim() {
        let mac = [2, 0, 0, 0, 0, 1];
        let b = beacon(b"ab", 11, mac, None);
        let f = b.bytes();
        assert_eq!(f[..4], [0x80, 0, 0, 0]);
        assert_eq!(f[10..16], mac);
        assert_eq!(f[16..22], mac);
        // Interval 100, capabilities 0x0021, then the SSID element.
        assert_eq!(f[32..38], [100, 0, 0x21, 0, 0, 2]);
        assert_eq!(f[38..40], *b"ab");
        assert_eq!(f[40..42], [1, 8]);
        assert_eq!(f[50..53], [3, 1, 11]);
        assert_eq!(usize::from(b.tim_offset), 53);
        assert_eq!(f[53..], [5, 4, 0, 1, 0, 0]);
    }

    #[test]
    fn auth_and_assoc_responses_go_back_to_the_sender() {
        let bssid = [2, 0, 0, 0, 0, 1];
        let sta = [7, 6, 5, 4, 3, 2];
        let mut req = [0; 30];
        req[0] = 0xB0;
        req[10..16].copy_from_slice(&sta);
        req[24..30].copy_from_slice(&[0, 0, 1, 0, 0, 0]);
        let r = auth_response(&req, bssid).unwrap();
        assert_eq!(r[4..10], sta);
        assert_eq!(r[10..16], bssid);
        assert_eq!(r[24..30], [0, 0, 2, 0, 0, 0]);
        req[26] = 3;
        assert!(auth_response(&req, bssid).is_none());

        let mut assoc = [0; 40];
        assoc[10..16].copy_from_slice(&sta);
        let r = assoc_response(&assoc, bssid, 0x0021, 1).unwrap();
        assert_eq!(r[0], 0x10);
        assert_eq!(r[4..10], sta);
        assert_eq!(r[24..32], [0x21, 0, 0, 0, 1, 0xC0, 1, 8]);
    }

    #[test]
    fn assoc_rates_join_both_rate_elements() {
        let mut req = [0; 28].to_vec();
        req.extend_from_slice(&[0, 2, b'a', b'b']);
        req.extend_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
        req.extend_from_slice(&[50, 2, 0x0C, 0x12]);
        let r = assoc_rates(&req);
        assert_eq!(r[..7], [6, 0x82, 0x84, 0x8B, 0x96, 0x0C, 0x12]);
        let p = sta_add(&[1, 2, 3, 4, 5, 6], &r, 1, 0);
        assert_eq!(p[..8], [1, 2, 3, 4, 5, 6, 6, 0x82]);
        assert_eq!(p[124..130], [1, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn data_frames_unwrap_to_ethernet() {
        // The T90's DHCP discover, as it arrived (head only).
        let f = [
            0x08, 0x01, 0x3A, 0x01, 0xCC, 0xC8, 0x37, 0x3D, 0x17, 0x88, 0x7E, 0x19, 0x18, 0xD5,
            0x47, 0xC8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x60, 0xF7, 0xAA, 0xAA, 0x03, 0x00,
            0x00, 0x00, 0x08, 0x00, 0x45, 0x10,
        ];
        let (dest, src, ty, payload) = data_to_ethernet(&f).unwrap();
        assert_eq!(dest, [0xFF; 6]);
        assert_eq!(src, [0x7E, 0x19, 0x18, 0xD5, 0x47, 0xC8]);
        assert_eq!(ty, 0x0800);
        assert_eq!(payload, [0x45, 0x10]);

        // The same, protected, with the CCMP header left in.
        let mut p: Vec<u8> = f[..24].to_vec();
        p[1] |= 0x40;
        p.extend_from_slice(&[1, 0, 0, 0x20, 0, 0, 0, 0]);
        p.extend_from_slice(&f[24..]);
        assert_eq!(data_to_ethernet(&p).unwrap().3, [0x45, 0x10]);
    }

    #[test]
    fn protected_beacons_carry_rsn_after_the_tim_and_set_privacy() {
        let rsn = [48, 2, 1, 0];
        let b = beacon(b"ab", 11, [0; 6], Some(&rsn));
        assert_eq!(b.capability(), 0x0031);
        assert_eq!(b.bytes()[34..36], [0x31, 0]);
        assert_eq!(b.bytes()[53..], [5, 4, 0, 1, 0, 0, 48, 2, 1, 0]);
        assert_eq!(usize::from(b.tim_offset), 53);
        let p = apm_start(0, 11, &b);
        assert_eq!(p[44..48], [9, 0, 0, 0]);
        assert_eq!(
            apm_start(0, 11, &beacon(b"ab", 11, [0; 6], None))[44..48],
            [0; 4]
        );
    }

    #[test]
    fn key_add_matches_the_crates_layout() {
        let pairwise = key_add(0, Some(3), 1, &[7; 16]);
        assert_eq!(pairwise[..2], [0, 3]);
        assert_eq!(pairwise[4], 16);
        assert_eq!(pairwise[8..24], [7; 16]);
        assert_eq!(pairwise[40..44], [2, 0, 0, 1]);
        let group = key_add(0, None, 1, &[7; 16]);
        assert_eq!(group[..2], [1, 0xFF]);
        assert_eq!(group[43], 0);
    }

    #[test]
    fn apm_start_fields_land_at_linux_offsets() {
        let b = beacon(b"ab", 11, [0; 6], None);
        let p = apm_start(3, 11, &b);
        assert_eq!(p[..5], [4, 0x82, 0x84, 0x8B, 0x96]);
        assert_eq!(p[14..16], 2462u16.to_le_bytes());
        assert_eq!(p[20..24], 2462u32.to_le_bytes());
        assert_eq!(p[36..38], 59u16.to_le_bytes());
        assert_eq!(p[38..40], 53u16.to_le_bytes());
        assert_eq!(p[40..42], 100u16.to_le_bytes());
        assert_eq!(p[48..52], [0x88, 0x8E, 6, 3]);
        let s = set_beacon(3, &b);
        assert_eq!(s[..4], [3, 0, 59, 0]);
        assert_eq!(s[4..63], *b.bytes());
    }

    #[test]
    fn scan_request_lists_channels_1_to_13() {
        let p = scan_start(0);
        assert_eq!(p[..6], [0x6C, 0x09, 0, 0, 20, 0]); // 2412
        assert_eq!(p[72..78], [0xA8, 0x09, 0, 0, 20, 0]); // 2472, ch 13
        assert_eq!(p[78..84], [0; 6]);
        assert_eq!(p[366..370], [0, 13, 1, 0]);
    }

    #[test]
    fn parses_a_scan_result() {
        let mut p = [0u8; 12 + 36 + 2 + 4 + 2 + 3];
        let frame_len = u16::try_from(p.len() - 12).unwrap();
        p[..2].copy_from_slice(&frame_len.to_le_bytes());
        p[4..6].copy_from_slice(&2437u16.to_le_bytes());
        p[9] = (-48i8).to_le_bytes()[0];
        p[12 + 16..12 + 22].copy_from_slice(&[1, 2, 3, 4, 5, 6]);
        // Supported rates first, then the SSID "abc".
        p[48..54].copy_from_slice(&[1, 4, 0x82, 0x84, 0x8B, 0x96]);
        p[54..59].copy_from_slice(&[0, 3, b'a', b'b', b'c']);
        let r = scan_result(&p).unwrap();
        assert_eq!((r.freq, r.channel(), r.rssi), (2437, 6, -48));
        assert_eq!(r.bssid, [1, 2, 3, 4, 5, 6]);
        assert_eq!(r.ssid, b"abc");
    }
}
