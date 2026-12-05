//! Minimal Bluetooth Classic L2CAP signaling + ACL reassembly + Joy-Con HID
//! packet helpers (`PSM 0x0011` HID Control & `PSM 0x0013` HID Interrupt).

use crate::input::{ControllerKind, ParsedReport, parse_standard_report};

pub const CID_SIGNALING: u16 = 0x0001;
pub const PSM_HID_CONTROL: u16 = 0x0011;
pub const PSM_HID_INTERRUPT: u16 = 0x0013;

pub const SIG_CMD_REJECT: u8 = 0x01;
pub const SIG_CONN_REQ: u8 = 0x02;
pub const SIG_CONN_RSP: u8 = 0x03;
pub const SIG_CONF_REQ: u8 = 0x04;
pub const SIG_CONF_RSP: u8 = 0x05;
pub const SIG_DISCONN_REQ: u8 = 0x06;
pub const SIG_DISCONN_RSP: u8 = 0x07;
pub const SIG_INFO_REQ: u8 = 0x0A;
pub const SIG_INFO_RSP: u8 = 0x0B;

pub const DEFAULT_LOCAL_MTU: u16 = 800;
const NEUTRAL_RUMBLE: [u8; 8] = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];

/// Reassembles fragmented HCI ACL packets into complete L2CAP PDUs
/// `(dest_cid, payload)` for a single ACL connection handle.
#[derive(Default, Debug)]
pub struct AclReassembler {
    expected_len: usize,
    cid: u16,
    buf: Vec<u8>,
}

impl AclReassembler {
    /// Feed one raw HCI ACL fragment (`pb_flag`: `0x02` = first, `0x01` = cont).
    /// Returns `Some((cid, payload))` when a complete L2CAP PDU is ready.
    pub fn push(&mut self, pb_flag: u8, data: &[u8]) -> Option<(u16, Vec<u8>)> {
        match pb_flag {
            0x02 | 0x00 => {
                // Start of a new L2CAP PDU: 4-byte L2CAP header (len_le16, cid_le16)
                if data.len() < 4 {
                    self.reset();
                    return None;
                }
                let l2cap_len = u16::from_le_bytes([data[0], data[1]]) as usize;
                let cid = u16::from_le_bytes([data[2], data[3]]);
                let body = &data[4..];
                if body.len() >= l2cap_len {
                    self.reset();
                    return Some((cid, body[..l2cap_len].to_vec()));
                }
                self.expected_len = l2cap_len;
                self.cid = cid;
                self.buf.clear();
                self.buf.extend_from_slice(body);
                None
            }
            0x01 => {
                // Continuation fragment. Broadcom controllers occasionally emit
                // zero-length continuation packets during encryption pause; ignore them.
                if data.is_empty() || self.expected_len == 0 {
                    return None;
                }
                self.buf.extend_from_slice(data);
                if self.buf.len() >= self.expected_len {
                    let cid = self.cid;
                    let mut full = std::mem::take(&mut self.buf);
                    full.truncate(self.expected_len);
                    self.expected_len = 0;
                    self.cid = 0;
                    return Some((cid, full));
                }
                None
            }
            _ => None,
        }
    }

    pub fn reset(&mut self) {
        self.expected_len = 0;
        self.cid = 0;
        self.buf.clear();
    }
}

/// Wrap an L2CAP payload with its 4-byte L2CAP header `(len, dest_cid)`.
pub fn wrap_l2cap(dest_cid: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    out.extend_from_slice(&dest_cid.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Build an L2CAP Signaling packet (`CID 0x0001`).
pub fn build_signaling(code: u8, ident: u8, params: &[u8]) -> Vec<u8> {
    let mut sig = Vec::with_capacity(4 + params.len());
    sig.push(code);
    sig.push(ident);
    sig.extend_from_slice(&(params.len() as u16).to_le_bytes());
    sig.extend_from_slice(params);
    wrap_l2cap(CID_SIGNALING, &sig)
}

pub fn build_conn_req(ident: u8, psm: u16, scid: u16) -> Vec<u8> {
    let mut p = [0u8; 4];
    p[0..2].copy_from_slice(&psm.to_le_bytes());
    p[2..4].copy_from_slice(&scid.to_le_bytes());
    build_signaling(SIG_CONN_REQ, ident, &p)
}

pub fn build_conn_rsp(ident: u8, dcid: u16, scid: u16, result: u16, status: u16) -> Vec<u8> {
    let mut p = [0u8; 8];
    p[0..2].copy_from_slice(&dcid.to_le_bytes());
    p[2..4].copy_from_slice(&scid.to_le_bytes());
    p[4..6].copy_from_slice(&result.to_le_bytes());
    p[6..8].copy_from_slice(&status.to_le_bytes());
    build_signaling(SIG_CONN_RSP, ident, &p)
}

pub fn build_conf_req(ident: u8, dcid: u16, mtu: u16) -> Vec<u8> {
    // dcid(2), flags(2)=0, opt_type(1)=0x01 (MTU), opt_len(1)=2, mtu(2)
    let mut p = [0u8; 8];
    p[0..2].copy_from_slice(&dcid.to_le_bytes());
    p[2..4].copy_from_slice(&0u16.to_le_bytes());
    p[4] = 0x01; // MTU option
    p[5] = 0x02;
    p[6..8].copy_from_slice(&mtu.to_le_bytes());
    build_signaling(SIG_CONF_REQ, ident, &p)
}

pub fn build_conf_rsp(ident: u8, scid: u16, mtu: Option<u16>) -> Vec<u8> {
    let mut p = Vec::with_capacity(10);
    p.extend_from_slice(&scid.to_le_bytes());
    p.extend_from_slice(&0u16.to_le_bytes()); // flags
    p.extend_from_slice(&0u16.to_le_bytes()); // result = Success
    if let Some(m) = mtu {
        p.push(0x01);
        p.push(0x02);
        p.extend_from_slice(&m.to_le_bytes());
    }
    build_signaling(SIG_CONF_RSP, ident, &p)
}

pub fn build_disconn_rsp(ident: u8, dcid: u16, scid: u16) -> Vec<u8> {
    let mut p = [0u8; 4];
    p[0..2].copy_from_slice(&dcid.to_le_bytes());
    p[2..4].copy_from_slice(&scid.to_le_bytes());
    build_signaling(SIG_DISCONN_RSP, ident, &p)
}

pub fn build_info_rsp_not_supported(ident: u8, info_type: u16) -> Vec<u8> {
    let mut p = [0u8; 4];
    p[0..2].copy_from_slice(&info_type.to_le_bytes());
    p[2..4].copy_from_slice(&0x0001u16.to_le_bytes()); // Not Supported
    build_signaling(SIG_INFO_RSP, ident, &p)
}

/// Extract the MTU option from an L2CAP Configure Request payload (starting at options).
pub fn parse_conf_mtu(options: &[u8]) -> Option<u16> {
    let mut i = 0;
    while i + 2 <= options.len() {
        let opt_type = options[i] & 0x7F;
        let opt_len = options[i + 1] as usize;
        if i + 2 + opt_len > options.len() {
            break;
        }
        if opt_type == 0x01 && opt_len == 2 {
            return Some(u16::from_le_bytes([options[i + 2], options[i + 3]]));
        }
        i += 2 + opt_len;
    }
    None
}

/// Build a full 50-byte L2CAP HID Interrupt payload for a Nintendo Switch
/// `OUTPUT 0x01` subcommand: `0xA2` (BT HID DATA|OUTPUT) + 49-byte report.
pub fn build_joycon_subcommand(packet_num: u8, subcmd: u8, args: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 50];
    out[0] = 0xA2; // Bluetooth HID DATA | OUTPUT header
    out[1] = 0x01; // Joy-Con Report ID 0x01 (rumble + subcommand)
    out[2] = packet_num & 0x0F;
    out[3..11].copy_from_slice(&NEUTRAL_RUMBLE);
    out[11] = subcmd;
    let copy_len = args.len().min(out.len() - 12);
    out[12..12 + copy_len].copy_from_slice(&args[..copy_len]);
    out
}

/// Build an 11-byte L2CAP HID Interrupt payload for a Nintendo Switch
/// `OUTPUT 0x10` rumble-only report: `0xA2` (BT HID DATA|OUTPUT) + `0x10` +
/// `packet_num` + 8-byte HD Rumble payload.
pub fn build_joycon_rumble(packet_num: u8, rumble: [u8; 8]) -> [u8; 11] {
    let mut out = [0u8; 11];
    out[0] = 0xA2;
    out[1] = 0x10;
    out[2] = packet_num & 0x0F;
    out[3..11].copy_from_slice(&rumble);
    out
}

/// Parsed Joy-Con HID Interrupt payload (`0xA1 <report_id> ...`).
#[derive(Clone, Debug)]
pub enum JoyConHidPacket {
    /// Subcommand reply (`0x21`): `(ack_byte, subcmd_id, reply_data)`.
    SubcmdReply {
        ack: u8,
        subcmd: u8,
        data: Vec<u8>,
    },
    /// Standard 60Hz full input report (`0x30`), decoded via JoyPair's parser.
    StandardInput(ParsedReport),
}

/// Parse an L2CAP payload received on the Joy-Con HID Interrupt channel.
pub fn parse_joycon_hid_packet(
    kind: ControllerKind,
    l2cap_payload: &[u8],
) -> Option<JoyConHidPacket> {
    if l2cap_payload.len() < 2 {
        return None;
    }
    // Strip Bluetooth HID DATA|INPUT transaction header (0xA1) if present.
    let report = if l2cap_payload[0] == 0xA1 {
        &l2cap_payload[1..]
    } else {
        l2cap_payload
    };
    if report.is_empty() {
        return None;
    }
    match report[0] {
        0x21 if report.len() >= 15 => Some(JoyConHidPacket::SubcmdReply {
            ack: report[13],
            subcmd: report[14],
            data: report[15..].to_vec(),
        }),
        0x30 => parse_standard_report(kind, report).map(JoyConHidPacket::StandardInput),
        _ => None,
    }
}

/// Decode controller type from a `0x02` (`Request device info`) subcommand reply.
/// Byte 2 of `0x02` reply data: 1 = Joy-Con (L), 2 = Joy-Con (R), 3 = Pro Controller.
pub fn kind_from_device_info_reply(data: &[u8]) -> Option<ControllerKind> {
    match *data.get(2)? {
        1 => Some(ControllerKind::JoyConLeft),
        2 => Some(ControllerKind::JoyConRight),
        3 => Some(ControllerKind::ProController),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reassembler_handles_single_and_fragmented_pdus_and_empty_cont() {
        let mut r = AclReassembler::default();
        // Empty continuation packet ignored cleanly
        assert_eq!(r.push(0x01, &[]), None);

        // Single-packet PDU
        let pdu = wrap_l2cap(0x0001, &[0x0A, 0x01, 0x02, 0x00, 0x02, 0x00]);
        assert_eq!(
            r.push(0x02, &pdu),
            Some((0x0001, vec![0x0A, 0x01, 0x02, 0x00, 0x02, 0x00]))
        );

        // Two-fragment PDU
        assert_eq!(r.push(0x02, &pdu[..6]), None);
        assert_eq!(r.push(0x01, &[]), None); // empty flush mid-packet
        assert_eq!(
            r.push(0x01, &pdu[6..]),
            Some((0x0001, vec![0x0A, 0x01, 0x02, 0x00, 0x02, 0x00]))
        );
    }

    #[test]
    fn joycon_subcommand_has_exact_50_byte_layout() {
        let pkt = build_joycon_subcommand(0x15, 0x06, &[0x00]);
        assert_eq!(pkt.len(), 50);
        assert_eq!(pkt[0], 0xA2);
        assert_eq!(pkt[1], 0x01);
        assert_eq!(pkt[2], 0x05); // masked to low nibble
        assert_eq!(&pkt[3..11], &NEUTRAL_RUMBLE);
        assert_eq!(pkt[11], 0x06);
        assert_eq!(pkt[12], 0x00);
        assert!(pkt[13..].iter().all(|&b| b == 0));
    }

    #[test]
    fn parses_device_info_reply_kind() {
        assert_eq!(
            kind_from_device_info_reply(&[0x03, 0x48, 0x01]),
            Some(ControllerKind::JoyConLeft)
        );
        assert_eq!(
            kind_from_device_info_reply(&[0x03, 0x48, 0x02]),
            Some(ControllerKind::JoyConRight)
        );
        assert_eq!(
            kind_from_device_info_reply(&[0x03, 0x48, 0x03]),
            Some(ControllerKind::ProController)
        );
    }
}
