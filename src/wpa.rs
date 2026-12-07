//! WPA2-Personal, access point side: the four-way handshake that proves a
//! station knows the passphrase and gives both ends the keys (IEEE 802.11
//! 12.7.6), with CCMP for both the pairwise and the group key.
//!
//! The caller moves the EAPOL frames (Ethernet type 0x888E) and installs
//! the keys in the radio; [`Authenticator`] builds and checks the frames.
//! Randomness (the nonce, the group key) also comes from the caller.

use aes::Aes128;
use aes::cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray};
use hmac::{Hmac, Mac};
use sha1::Sha1;

/// The Ethernet type of EAPOL, which carries the handshake.
pub const EAPOL: u16 = 0x888E;

/// The RSN element for the beacon and the handshake: version 1, CCMP as
/// the group and only pairwise cipher, PSK as the only key management.
pub const RSN_ELEMENT: [u8; 22] = [
    48, 20, 1, 0, 0x00, 0x0F, 0xAC, 4, 1, 0, 0x00, 0x0F, 0xAC, 4, 1, 0, 0x00, 0x0F, 0xAC, 2, 0, 0,
];

/// Key information bits of an EAPOL-Key frame.
mod info {
    /// HMAC-SHA1 MICs, AES key wrap.
    pub const VERSION_2: u16 = 0x0002;
    pub const PAIRWISE: u16 = 0x0008;
    pub const INSTALL: u16 = 0x0040;
    pub const ACK: u16 = 0x0080;
    pub const MIC: u16 = 0x0100;
    pub const SECURE: u16 = 0x0200;
    pub const ENCRYPTED: u16 = 0x1000;
}

/// Offsets in an EAPOL-Key frame, counted from the EAPOL header.
mod at {
    pub const INFO: usize = 5;
    pub const KEY_LEN: usize = 7;
    pub const REPLAY: usize = 9;
    pub const NONCE: usize = 17;
    pub const MIC: usize = 81;
    pub const DATA_LEN: usize = 97;
    pub const DATA: usize = 99;
}

/// The longest EAPOL-Key frame handled, with room for any station's RSN
/// element.
const MAX_FRAME: usize = 256;

/// What went wrong with a station's frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not an EAPOL-Key frame, or cut short.
    Malformed,
    /// Not the message expected now, or a stale replay counter.
    Unexpected,
    /// The MIC is wrong: the station has another passphrase.
    Mic,
    /// The station's RSN element offers other ciphers or key management.
    Rsn,
}

/// The pairwise transient key: confirmation key (MICs), encryption key
/// (key data) and temporal key (the CCMP key for the radio).
#[derive(Clone, Copy)]
pub struct Ptk {
    /// Key confirmation key.
    pub kck: [u8; 16],
    /// Key encryption key.
    pub kek: [u8; 16],
    /// Temporal key.
    pub tk: [u8; 16],
}

/// The pairwise master key for `passphrase` on network `ssid`
/// (PBKDF2-HMAC-SHA1, 4096 rounds).
#[must_use]
pub fn pmk(passphrase: &[u8], ssid: &[u8]) -> [u8; 32] {
    let mut pmk = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha1>(passphrase, ssid, 4096, &mut pmk);
    pmk
}

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// The PTK of a handshake between access point `aa` and station `spa`
/// (the PRF over both addresses and nonces, smaller first).
#[must_use]
pub fn ptk(
    pmk: &[u8; 32],
    aa: &[u8; 6],
    spa: &[u8; 6],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
) -> Ptk {
    let (a1, a2) = if aa < spa { (aa, spa) } else { (spa, aa) };
    let (n1, n2) = if anonce < snonce {
        (anonce, snonce)
    } else {
        (snonce, anonce)
    };
    let mut out = [0; 60];
    for (i, chunk) in out.chunks_mut(20).enumerate() {
        let counter = [u8::try_from(i).unwrap_or(0)];
        let block = hmac_sha1(
            pmk,
            &[b"Pairwise key expansion\0", a1, a2, n1, n2, &counter],
        );
        chunk.copy_from_slice(&block);
    }
    let mut ptk = Ptk {
        kck: [0; 16],
        kek: [0; 16],
        tk: [0; 16],
    };
    ptk.kck.copy_from_slice(&out[..16]);
    ptk.kek.copy_from_slice(&out[16..32]);
    ptk.tk.copy_from_slice(&out[32..48]);
    ptk
}

/// The MIC of EAPOL frame `frame`, whose MIC field must be zero.
#[must_use]
pub fn mic(kck: &[u8; 16], frame: &[u8]) -> [u8; 16] {
    let mut m = [0; 16];
    m.copy_from_slice(&hmac_sha1(kck, &[frame])[..16]);
    m
}

/// AES key wrap (RFC 3394) of `plain` (a multiple of 8 bytes, at least 16)
/// into `out`, 8 bytes longer. Returns the length written.
///
/// # Panics
///
/// If `plain` is not a multiple of 8 bytes or `out` is too short.
pub fn key_wrap(kek: &[u8; 16], plain: &[u8], out: &mut [u8]) -> usize {
    assert!(
        plain.len().is_multiple_of(8) && plain.len() >= 16,
        "key wrap input"
    );
    let n = plain.len() / 8;
    let cipher = Aes128::new(GenericArray::from_slice(kek));
    let mut a = [0xA6u8; 8];
    out[8..8 + plain.len()].copy_from_slice(plain);
    for j in 0..6 {
        for i in 1..=n {
            let mut block = GenericArray::from([0u8; 16]);
            block[..8].copy_from_slice(&a);
            block[8..].copy_from_slice(&out[8 * i..8 * i + 8]);
            cipher.encrypt_block(&mut block);
            let t = u64::try_from(n * j + i).unwrap_or(0).to_be_bytes();
            for (k, byte) in a.iter_mut().enumerate() {
                *byte = block[k] ^ t[k];
            }
            out[8 * i..8 * i + 8].copy_from_slice(&block[8..]);
        }
    }
    out[..8].copy_from_slice(&a);
    8 + plain.len()
}

/// Writes an EAPOL-Key frame (EAPOL version 2, RSN descriptor, CCMP key
/// length) into `out` with a zero MIC. Returns its length.
fn eapol_key(out: &mut [u8], key_info: u16, replay: u64, nonce: &[u8; 32], data: &[u8]) -> usize {
    let len = at::DATA + data.len();
    let f = &mut out[..len];
    f.fill(0);
    f[0] = 2;
    f[1] = 3;
    f[2..4].copy_from_slice(&u16::try_from(len - 4).unwrap_or(0).to_be_bytes());
    f[4] = 2;
    f[at::INFO..at::INFO + 2].copy_from_slice(&key_info.to_be_bytes());
    f[at::KEY_LEN..at::KEY_LEN + 2].copy_from_slice(&16u16.to_be_bytes());
    f[at::REPLAY..at::REPLAY + 8].copy_from_slice(&replay.to_be_bytes());
    f[at::NONCE..at::NONCE + 32].copy_from_slice(nonce);
    f[at::DATA_LEN..at::DATA]
        .copy_from_slice(&u16::try_from(data.len()).unwrap_or(0).to_be_bytes());
    f[at::DATA..].copy_from_slice(data);
    len
}

/// The fields of a station's EAPOL-Key frame that the handshake checks.
struct Received<'a> {
    info: u16,
    replay: u64,
    nonce: &'a [u8],
    data: &'a [u8],
}

fn parse(frame: &[u8]) -> Result<Received<'_>, Error> {
    if frame.len() < at::DATA || frame.len() > MAX_FRAME || frame[1] != 3 || frame[4] != 2 {
        return Err(Error::Malformed);
    }
    let data_len = usize::from(u16::from_be_bytes([
        frame[at::DATA_LEN],
        frame[at::DATA_LEN + 1],
    ]));
    let data = frame
        .get(at::DATA..at::DATA + data_len)
        .ok_or(Error::Malformed)?;
    let mut replay = [0; 8];
    replay.copy_from_slice(&frame[at::REPLAY..at::REPLAY + 8]);
    Ok(Received {
        info: u16::from_be_bytes([frame[at::INFO], frame[at::INFO + 1]]),
        replay: u64::from_be_bytes(replay),
        nonce: &frame[at::NONCE..at::NONCE + 32],
        data,
    })
}

/// Checks `frame`'s MIC with `kck`.
fn check_mic(kck: &[u8; 16], frame: &[u8]) -> Result<(), Error> {
    let mut copy = [0; MAX_FRAME];
    let copy = &mut copy[..frame.len()];
    copy.copy_from_slice(frame);
    copy[at::MIC..at::MIC + 16].fill(0);
    // Not constant-time; a station learns no more than pass or fail here.
    if mic(kck, copy) == frame[at::MIC..at::MIC + 16] {
        Ok(())
    } else {
        Err(Error::Mic)
    }
}

/// Where a station's handshake stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Message 1 not sent yet.
    Start,
    /// Message 1 sent; waiting for message 2.
    SentM1,
    /// Message 3 sent; waiting for message 4.
    SentM3,
    /// Both ends hold the keys.
    Done,
}

/// The access point's side of one station's four-way handshake.
pub struct Authenticator {
    pmk: [u8; 32],
    aa: [u8; 6],
    spa: [u8; 6],
    anonce: [u8; 32],
    gtk: [u8; 16],
    replay: u64,
    ptk: Option<Ptk>,
    stage: Stage,
}

impl Authenticator {
    /// A handshake between access point `aa` and station `spa` for `pmk`,
    /// with nonce `anonce` and group key `gtk` (index 1), both random.
    #[must_use]
    pub fn new(pmk: [u8; 32], aa: [u8; 6], spa: [u8; 6], anonce: [u8; 32], gtk: [u8; 16]) -> Self {
        Self {
            pmk,
            aa,
            spa,
            anonce,
            gtk,
            replay: 0,
            ptk: None,
            stage: Stage::Start,
        }
    }

    /// Message 1 (the nonce) into `out`; returns its length.
    pub fn message1(&mut self, out: &mut [u8]) -> usize {
        self.replay += 1;
        self.stage = Stage::SentM1;
        eapol_key(
            out,
            info::VERSION_2 | info::PAIRWISE | info::ACK,
            self.replay,
            &self.anonce,
            &[],
        )
    }

    /// Checks message 2 (the station's nonce, MIC and RSN element) and
    /// writes message 3 (install the keys; the RSN element and the group
    /// key, wrapped) into `out`. Returns its length.
    ///
    /// # Errors
    ///
    /// [`Error`] if `frame` is not a good message 2.
    pub fn on_message2(&mut self, frame: &[u8], out: &mut [u8]) -> Result<usize, Error> {
        let m = parse(frame)?;
        if self.stage != Stage::SentM1
            || m.info & (info::ACK | info::INSTALL) != 0
            || m.info & (info::MIC | info::PAIRWISE) != (info::MIC | info::PAIRWISE)
            || m.replay != self.replay
        {
            return Err(Error::Unexpected);
        }
        // The station must pick what the beacon offers: version, group
        // cipher, one pairwise cipher and one key management, all ours.
        // Its capabilities (bytes 20-21) may differ.
        if m.data.len() < 20 || m.data[0] != RSN_ELEMENT[0] || m.data[2..20] != RSN_ELEMENT[2..20] {
            return Err(Error::Rsn);
        }
        let mut snonce = [0; 32];
        snonce.copy_from_slice(m.nonce);
        let ptk = ptk(&self.pmk, &self.aa, &self.spa, &self.anonce, &snonce);
        check_mic(&ptk.kck, frame)?;
        self.ptk = Some(ptk);

        // Key data: our RSN element, then the group key's KDE (index 1),
        // padded with 0xDD and zeros to a multiple of 8 for the key wrap.
        let mut plain = [0; 48];
        plain[..22].copy_from_slice(&RSN_ELEMENT);
        plain[22..30].copy_from_slice(&[0xDD, 22, 0x00, 0x0F, 0xAC, 1, 1, 0]);
        plain[30..46].copy_from_slice(&self.gtk);
        plain[46] = 0xDD;
        let mut wrapped = [0; 56];
        let wrapped_len = key_wrap(&ptk.kek, &plain, &mut wrapped);

        self.replay += 1;
        let len = eapol_key(
            out,
            info::VERSION_2
                | info::PAIRWISE
                | info::INSTALL
                | info::ACK
                | info::MIC
                | info::SECURE
                | info::ENCRYPTED,
            self.replay,
            &self.anonce,
            &wrapped[..wrapped_len],
        );
        let m = mic(&ptk.kck, &out[..len]);
        out[at::MIC..at::MIC + 16].copy_from_slice(&m);
        self.stage = Stage::SentM3;
        Ok(len)
    }

    /// Checks message 4 and returns the temporal key to install for the
    /// station (CCMP, key index 0).
    ///
    /// # Errors
    ///
    /// [`Error`] if `frame` is not a good message 4.
    pub fn on_message4(&mut self, frame: &[u8]) -> Result<[u8; 16], Error> {
        let m = parse(frame)?;
        let Some(ptk) = self.ptk else {
            return Err(Error::Unexpected);
        };
        if self.stage != Stage::SentM3
            || m.info & info::ACK != 0
            || m.info & (info::MIC | info::SECURE) != (info::MIC | info::SECURE)
            || m.replay != self.replay
        {
            return Err(Error::Unexpected);
        }
        check_mic(&ptk.kck, frame)?;
        self.stage = Stage::Done;
        Ok(ptk.tk)
    }

    /// Whether message 1 went out and message 2 has not come yet.
    #[must_use]
    pub fn awaiting_message2(&self) -> bool {
        self.stage == Stage::SentM1
    }

    /// Whether the handshake is complete.
    #[must_use]
    pub fn done(&self) -> bool {
        self.stage == Stage::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockDecrypt;

    fn hex<const N: usize>(s: &str) -> [u8; N] {
        let mut out = [0; N];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap();
        }
        out
    }

    #[test]
    fn pmk_matches_the_standards_vector() {
        // IEEE 802.11 J.4.2: "password" on "IEEE".
        assert_eq!(
            pmk(b"password", b"IEEE"),
            hex::<32>("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e")
        );
    }

    #[test]
    fn key_wrap_matches_rfc_3394() {
        // RFC 3394 4.1: 128-bit key data with a 128-bit KEK.
        let kek = hex::<16>("000102030405060708090a0b0c0d0e0f");
        let plain = hex::<16>("00112233445566778899aabbccddeeff");
        let mut out = [0; 24];
        assert_eq!(key_wrap(&kek, &plain, &mut out), 24);
        assert_eq!(
            out,
            hex::<24>("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5")
        );
    }

    /// RFC 3394 unwrap, as a station would; returns `None` on a bad check.
    fn key_unwrap(kek: &[u8; 16], wrapped: &[u8], out: &mut [u8]) -> Option<usize> {
        let n = wrapped.len() / 8 - 1;
        let cipher = Aes128::new(GenericArray::from_slice(kek));
        let mut a = [0; 8];
        a.copy_from_slice(&wrapped[..8]);
        out[..8 * n].copy_from_slice(&wrapped[8..]);
        for j in (0..6).rev() {
            for i in (1..=n).rev() {
                let t = u64::try_from(n * j + i).unwrap().to_be_bytes();
                let mut block = GenericArray::from([0u8; 16]);
                for k in 0..8 {
                    block[k] = a[k] ^ t[k];
                }
                block[8..].copy_from_slice(&out[8 * (i - 1)..8 * i]);
                cipher.decrypt_block(&mut block);
                a.copy_from_slice(&block[..8]);
                out[8 * (i - 1)..8 * i].copy_from_slice(&block[8..]);
            }
        }
        (a == [0xA6; 8]).then_some(8 * n)
    }

    const AA: [u8; 6] = [2, 0, 0, 0, 0, 1];
    const SPA: [u8; 6] = [7, 6, 5, 4, 3, 2];
    const ANONCE: [u8; 32] = [0x11; 32];
    const SNONCE: [u8; 32] = [0x22; 32];
    const GTK: [u8; 16] = [0x33; 16];

    /// The station's message 2 or 4 for `pmk`, as a supplicant builds it.
    fn station_message(
        pmk: &[u8; 32],
        key_info: u16,
        replay: u64,
        data: &[u8],
    ) -> ([u8; MAX_FRAME], usize) {
        let ptk = ptk(pmk, &AA, &SPA, &ANONCE, &SNONCE);
        let mut f = [0; MAX_FRAME];
        let nonce = if key_info & info::SECURE == 0 {
            SNONCE
        } else {
            [0; 32]
        };
        let len = eapol_key(&mut f, key_info, replay, &nonce, data);
        let m = mic(&ptk.kck, &f[..len]);
        f[at::MIC..at::MIC + 16].copy_from_slice(&m);
        (f, len)
    }

    #[test]
    fn a_station_with_the_passphrase_completes_the_handshake() {
        let pmk = pmk(b"correct horse", b"rockchip-hal");
        let mut ap = Authenticator::new(pmk, AA, SPA, ANONCE, GTK);
        let mut out = [0; MAX_FRAME];
        let len = ap.message1(&mut out);
        assert_eq!(len, 99);
        assert_eq!(out[at::INFO..at::INFO + 2], [0x00, 0x8A]);
        assert_eq!(out[at::NONCE..at::NONCE + 32], ANONCE);

        let rsn = [
            48, 20, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 2, 0x0C, 0,
        ];
        let (m2, m2_len) = station_message(&pmk, 0x010A, 1, &rsn);
        let len = ap.on_message2(&m2[..m2_len], &mut out).unwrap();
        let m3 = &out[..len];
        assert_eq!(m3[at::INFO..at::INFO + 2], [0x13, 0xCA]);
        let ptk = ptk(&pmk, &AA, &SPA, &ANONCE, &SNONCE);
        check_mic(&ptk.kck, m3).unwrap();
        let mut plain = [0; 48];
        let n = key_unwrap(&ptk.kek, &m3[at::DATA..], &mut plain).unwrap();
        assert_eq!(n, 48);
        assert_eq!(plain[..22], RSN_ELEMENT);
        assert_eq!(plain[30..46], GTK);

        let (m4, m4_len) = station_message(&pmk, 0x030A, 2, &[]);
        assert_eq!(ap.on_message4(&m4[..m4_len]), Ok(ptk.tk));
        assert!(ap.done());
    }

    #[test]
    fn a_wrong_passphrase_fails_the_mic() {
        let mut ap = Authenticator::new(pmk(b"right one", b"net"), AA, SPA, ANONCE, GTK);
        let mut out = [0; MAX_FRAME];
        ap.message1(&mut out);
        let (m2, len) = station_message(&pmk(b"wrong one", b"net"), 0x010A, 1, &RSN_ELEMENT);
        assert_eq!(ap.on_message2(&m2[..len], &mut out), Err(Error::Mic));
    }

    #[test]
    fn tkip_only_stations_are_refused() {
        let pmk = pmk(b"pass phrase", b"net");
        let mut ap = Authenticator::new(pmk, AA, SPA, ANONCE, GTK);
        let mut out = [0; MAX_FRAME];
        ap.message1(&mut out);
        let mut rsn = RSN_ELEMENT;
        rsn[13] = 2;
        let (m2, len) = station_message(&pmk, 0x010A, 1, &rsn);
        assert_eq!(ap.on_message2(&m2[..len], &mut out), Err(Error::Rsn));
    }
}
