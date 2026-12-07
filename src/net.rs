//! Just enough IPv4 for one client on a private link: ARP replies for this
//! address, a DHCP server with one lease, and ping replies. Packets are
//! Ethernet payloads (what follows the 14-byte header), so this works on
//! whatever carries them.

/// The Ethernet type of IPv4.
pub const IPV4: u16 = 0x0800;
/// The Ethernet type of ARP.
pub const ARP: u16 = 0x0806;
/// The broadcast address.
pub const BROADCAST: [u8; 6] = [0xFF; 6];

/// This end of the link: its addresses and the one address it leases.
pub struct Responder {
    /// This end's hardware address.
    pub mac: [u8; 6],
    /// This end's IPv4 address, also the client's gateway and DNS server.
    pub ip: [u8; 4],
    /// The address the client gets, in this end's /24.
    pub lease: [u8; 4],
}

/// What a reply is: where it goes, its Ethernet type and its length in the
/// output buffer.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    /// The destination hardware address.
    pub dest: [u8; 6],
    /// The Ethernet type.
    pub ethertype: u16,
    /// How many bytes of the output buffer it fills.
    pub len: usize,
    /// What it answers, for a log line.
    pub what: &'static str,
}

/// DHCP message types (option 53).
mod dhcp {
    pub const DISCOVER: u8 = 1;
    pub const OFFER: u8 = 2;
    pub const REQUEST: u8 = 3;
    pub const ACK: u8 = 5;
}

/// How long the lease lasts, seconds.
const LEASE_SECS: u32 = 3600;
/// The smallest BOOTP message clients accept, without the IP and UDP
/// headers.
const BOOTP_MIN: usize = 300;

impl Responder {
    /// Answers `payload` of type `ethertype` from `src`, writing the answer
    /// into `out` (at least 400 bytes). `None` if it needs no answer.
    #[must_use]
    pub fn respond(
        &self,
        src: [u8; 6],
        ethertype: u16,
        payload: &[u8],
        out: &mut [u8],
    ) -> Option<Reply> {
        match ethertype {
            ARP => self.arp(payload, out),
            IPV4 => self.ipv4(src, payload, out),
            _ => None,
        }
    }

    /// An ARP reply to a request for this address.
    fn arp(&self, req: &[u8], out: &mut [u8]) -> Option<Reply> {
        // Ethernet and IPv4, request, asking for this address.
        if req.get(..8)? != [0, 1, 8, 0, 6, 4, 0, 1] || req.get(24..28)? != self.ip {
            return None;
        }
        let sender_mac: [u8; 6] = req.get(8..14)?.try_into().ok()?;
        let out = &mut out[..28];
        out[..6].copy_from_slice(&[0, 1, 8, 0, 6, 4]);
        out[6..8].copy_from_slice(&[0, 2]);
        out[8..14].copy_from_slice(&self.mac);
        out[14..18].copy_from_slice(&self.ip);
        out[18..28].copy_from_slice(req.get(8..18)?);
        Some(Reply {
            dest: sender_mac,
            ethertype: ARP,
            len: 28,
            what: "ARP reply",
        })
    }

    fn ipv4(&self, src: [u8; 6], pkt: &[u8], out: &mut [u8]) -> Option<Reply> {
        let ihl = usize::from(pkt.first()? & 0x0F) * 4;
        if pkt[0] >> 4 != 4 || ihl < 20 {
            return None;
        }
        let total = usize::from(u16::from_be_bytes([*pkt.get(2)?, *pkt.get(3)?]));
        let body = pkt.get(ihl..total)?;
        let dst: [u8; 4] = pkt.get(16..20)?.try_into().ok()?;
        match pkt[9] {
            1 if dst == self.ip => self.ping(pkt, body, out).map(|len| Reply {
                dest: src,
                ethertype: IPV4,
                len,
                what: "ping reply",
            }),
            17 if body.get(2..4)? == 67u16.to_be_bytes() => self.dhcp(body.get(8..)?, out),
            _ => None,
        }
    }

    /// An echo reply to echo request `icmp` in IPv4 packet `pkt`.
    fn ping(&self, pkt: &[u8], icmp: &[u8], out: &mut [u8]) -> Option<usize> {
        if *icmp.first()? != 8 || icmp.len() + 20 > out.len() {
            return None;
        }
        let src: [u8; 4] = pkt.get(12..16)?.try_into().ok()?;
        let len = 20 + icmp.len();
        ip_header(out, self.ip, src, 1, len);
        let reply = &mut out[20..len];
        reply.copy_from_slice(icmp);
        reply[0] = 0;
        reply[2..4].fill(0);
        let sum = checksum(reply);
        reply[2..4].copy_from_slice(&sum.to_be_bytes());
        Some(len)
    }

    /// An offer to a discover, an acknowledgement to a request, for BOOTP
    /// message `msg`, sent to the client's hardware address.
    fn dhcp(&self, msg: &[u8], out: &mut [u8]) -> Option<Reply> {
        if *msg.first()? != 1 || msg.get(236..240)? != [99, 130, 83, 99] {
            return None;
        }
        let (kind, what) = match *option(msg.get(240..)?, 53)?.first()? {
            dhcp::DISCOVER => (dhcp::OFFER, "DHCP offer"),
            dhcp::REQUEST => (dhcp::ACK, "DHCP acknowledgement"),
            _ => return None,
        };
        let chaddr: [u8; 6] = msg.get(28..34)?.try_into().ok()?;
        let b = &mut out[28..28 + BOOTP_MIN];
        b.fill(0);
        b[..4].copy_from_slice(&[2, 1, 6, 0]);
        // Transaction id; flags as the client sent them.
        b[4..8].copy_from_slice(msg.get(4..8)?);
        b[10..12].copy_from_slice(msg.get(10..12)?);
        b[16..20].copy_from_slice(&self.lease);
        b[20..24].copy_from_slice(&self.ip);
        b[28..44].copy_from_slice(msg.get(28..44)?);
        b[236..240].copy_from_slice(&[99, 130, 83, 99]);
        let mut n = 240;
        let mut put = |bytes: &[u8]| {
            b[n..n + bytes.len()].copy_from_slice(bytes);
            n += bytes.len();
        };
        put(&[53, 1, kind]);
        put(&[54, 4]);
        put(&self.ip);
        put(&[51, 4]);
        put(&LEASE_SECS.to_be_bytes());
        put(&[1, 4, 255, 255, 255, 0]);
        put(&[3, 4]);
        put(&self.ip);
        put(&[6, 4]);
        put(&self.ip);
        put(&[255]);
        let len = 28 + BOOTP_MIN;
        // To the leased address at the client's hardware address, which
        // clients that do not yet have the address accept from a server.
        ip_header(out, self.ip, self.lease, 17, len);
        let udp = &mut out[20..28];
        udp[..2].copy_from_slice(&67u16.to_be_bytes());
        udp[2..4].copy_from_slice(&68u16.to_be_bytes());
        udp[4..6].copy_from_slice(&u16::try_from(len - 20).ok()?.to_be_bytes());
        // A zero UDP checksum means none, which IPv4 allows.
        udp[6..8].fill(0);
        Some(Reply {
            dest: chaddr,
            ethertype: IPV4,
            len,
            what,
        })
    }
}

/// The value of DHCP option `code` in `options`.
fn option(mut options: &[u8], code: u8) -> Option<&[u8]> {
    loop {
        match options {
            [255, ..] | [] => return None,
            [0, rest @ ..] => options = rest,
            [c, len, rest @ ..] => {
                let body = rest.get(..usize::from(*len))?;
                if *c == code {
                    return Some(body);
                }
                options = &rest[usize::from(*len)..];
            }
            [_] => return None,
        }
    }
}

/// Writes a 20-byte IPv4 header for a `len`-byte packet of `protocol`.
///
/// # Panics
///
/// If `len` does not fit in 16 bits.
fn ip_header(out: &mut [u8], src: [u8; 4], dst: [u8; 4], protocol: u8, len: usize) {
    let h = &mut out[..20];
    h.fill(0);
    h[0] = 0x45;
    h[2..4].copy_from_slice(&u16::try_from(len).expect("packet too long").to_be_bytes());
    h[8] = 64;
    h[9] = protocol;
    h[12..16].copy_from_slice(&src);
    h[16..20].copy_from_slice(&dst);
    let sum = checksum(h);
    h[10..12].copy_from_slice(&sum.to_be_bytes());
}

/// The Internet checksum of `data` (RFC 1071).
#[must_use]
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = data
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c.get(1).copied().unwrap_or(0)])))
        .sum();
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !u16::try_from(sum).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    const ME: Responder = Responder {
        mac: [2, 0, 0, 0, 0, 1],
        ip: [192, 168, 4, 1],
        lease: [192, 168, 4, 2],
    };
    const PHONE: [u8; 6] = [7, 6, 5, 4, 3, 2];

    #[test]
    fn answers_arp_for_its_address_only() {
        let mut req = [0, 1, 8, 0, 6, 4, 0, 1].to_vec();
        req.extend_from_slice(&PHONE);
        req.extend_from_slice(&[192, 168, 4, 2]);
        req.extend_from_slice(&[0; 6]);
        req.extend_from_slice(&[192, 168, 4, 1]);
        let mut out = [0; 400];
        let r = ME.respond(PHONE, ARP, &req, &mut out).unwrap();
        assert_eq!((r.dest, r.len), (PHONE, 28));
        assert_eq!(out[6..18], [0, 2, 2, 0, 0, 0, 0, 1, 192, 168, 4, 1]);
        assert_eq!(out[18..28], req[8..18]);
        req[27] = 9;
        assert!(ME.respond(PHONE, ARP, &req, &mut out).is_none());
    }

    fn dhcp_request(kind: u8) -> Vec<u8> {
        let mut bootp = vec![0; 240];
        bootp[..3].copy_from_slice(&[1, 1, 6]);
        bootp[4..8].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        bootp[28..34].copy_from_slice(&PHONE);
        bootp[236..240].copy_from_slice(&[99, 130, 83, 99]);
        bootp.extend_from_slice(&[0, 53, 1, kind, 255]);
        let mut pkt = vec![0; 28];
        let len = pkt.len() + bootp.len();
        ip_header(&mut pkt, [0; 4], [255; 4], 17, len);
        pkt[20..24].copy_from_slice(&[0, 68, 0, 67]);
        pkt.extend_from_slice(&bootp);
        pkt
    }

    #[test]
    fn offers_then_acknowledges_the_lease() {
        let mut out = [0; 400];
        for (kind, answer) in [(dhcp::DISCOVER, dhcp::OFFER), (dhcp::REQUEST, dhcp::ACK)] {
            let r = ME
                .respond(PHONE, IPV4, &dhcp_request(kind), &mut out)
                .unwrap();
            assert_eq!((r.dest, r.len), (PHONE, 328));
            assert_eq!(checksum(&out[..20]), 0);
            assert_eq!(out[16..20], [192, 168, 4, 2]);
            assert_eq!(out[20..24], [0, 67, 0, 68]);
            let b = &out[28..];
            assert_eq!(b[4..8], [0xDE, 0xAD, 0xBE, 0xEF]);
            assert_eq!(b[16..20], [192, 168, 4, 2]);
            assert_eq!(b[28..34], PHONE);
            assert_eq!(option(&b[240..], 53), Some(&[answer][..]));
            assert_eq!(option(&b[240..], 54), Some(&[192, 168, 4, 1][..]));
        }
    }

    #[test]
    fn answers_ping_with_a_valid_checksum() {
        let mut pkt = vec![0; 20];
        let icmp = [8, 0, 0, 0, 0, 1, 0, 1, b'h', b'i'];
        ip_header(&mut pkt, [192, 168, 4, 2], [192, 168, 4, 1], 1, 30);
        pkt.extend_from_slice(&icmp);
        let mut out = [0; 400];
        let r = ME.respond(PHONE, IPV4, &pkt, &mut out).unwrap();
        assert_eq!(r.len, 30);
        assert_eq!(out[16..20], [192, 168, 4, 2]);
        assert_eq!(out[20], 0);
        assert_eq!(checksum(&out[20..30]), 0);
        assert_eq!(out[24..30], icmp[4..]);
    }
}
