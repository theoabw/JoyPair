//! Cemuhook DSU (UDP 26760) motion and controller server.
//!
//! Pure Rust implementation over `std::net::UdpSocket` with zero external
//! dependencies. Works with Dolphin, Cemu, Ryujinx, Yuzu/Eden, PCSX2, and any
//! other DSU v1001 client.

use std::{
    collections::HashMap,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use super::{
    ControllerInput, Link,
    imu::ImuReading,
    mapping::{
        A, B, BACK, DOWN, GamepadState, GUIDE, LB, LEFT, LTHUMB, RB, RIGHT, RTHUMB, START, UP, X,
        Y,
    },
};

pub const DSU_DEFAULT_PORT: u16 = 26760;
const DSU_PROTOCOL_VERSION: u16 = 1001;
const DSU_SERVER_ID: u32 = 0x4A50_4149; // "JPAI"
const DSU_MAGIC_SERVER: [u8; 4] = *b"DSUS";
const DSU_MAGIC_CLIENT: [u8; 4] = *b"DSUC";

const MSG_VERSION: u32 = 0x0010_0000;
const MSG_PORTS: u32 = 0x0010_0001;
const MSG_DATA: u32 = 0x0010_0002;

const CLIENT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_SLOTS: usize = 4;

/// Controller state published into one of the 4 DSU slots.
#[derive(Clone, Debug, Default)]
pub struct DsuSlotState {
    pub connected: bool,
    pub link: Link,
    /// Stable 6-byte synthetic MAC for this slot.
    pub mac: [u8; 6],
    /// Battery bucket (`0, 2, 4, 6, 8`).
    pub battery: u8,
    pub charging: bool,
    pub gamepad: GamepadState,
    pub capture: bool,
    pub imu: Option<ImuReading>,
}

#[derive(Clone, Debug)]
struct Subscription {
    flags: u8,
    slot: u8,
    mac: [u8; 6],
    last_seen: Instant,
}

impl Subscription {
    fn matches(&self, slot: u8, mac: [u8; 6]) -> bool {
        if self.flags == 0 {
            return true;
        }
        let by_slot = (self.flags & 0x01) != 0 && self.slot == slot;
        let by_mac = (self.flags & 0x02) != 0 && self.mac == mac;
        by_slot || by_mac
    }
}

/// Non-blocking Cemuhook DSU UDP server.
pub struct DsuServer {
    socket: Option<UdpSocket>,
    port: u16,
    started_at: Instant,
    subscribers: HashMap<SocketAddr, Subscription>,
    packet_counters: [u32; MAX_SLOTS],
    slots: [DsuSlotState; MAX_SLOTS],
    bind_error: Option<String>,
}

impl DsuServer {
    pub fn new(port: u16) -> Self {
        Self {
            socket: None,
            port,
            started_at: Instant::now(),
            subscribers: HashMap::new(),
            packet_counters: [0; MAX_SLOTS],
            slots: std::array::from_fn(|_| DsuSlotState::default()),
            bind_error: None,
        }
    }

    pub fn is_listening(&self) -> bool {
        self.socket.is_some()
    }

    pub fn error(&self) -> Option<String> {
        self.bind_error.clone()
    }

    pub fn client_count(&self) -> usize {
        self.subscribers.len()
    }

    pub fn status_line(&self) -> Option<String> {
        if let Some(err) = &self.bind_error {
            return Some(err.clone());
        }
        if self.socket.is_some() {
            let clients = self.subscribers.len();
            let suffix = match clients {
                0 => "waiting for emulator".to_string(),
                1 => "1 client connected".to_string(),
                n => format!("{n} clients connected"),
            };
            Some(format!("127.0.0.1:{} ({suffix})", self.port))
        } else {
            None
        }
    }

    /// Enable or disable the UDP socket cleanly.
    pub fn set_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.socket = None;
            self.subscribers.clear();
            self.bind_error = None;
            return;
        }
        if self.socket.is_some() {
            return;
        }
        match UdpSocket::bind(("127.0.0.1", self.port)) {
            Ok(sock) => {
                if let Err(err) = sock.set_nonblocking(true) {
                    self.bind_error = Some(format!(
                        "Couldn't set DSU socket non-blocking on UDP {}: {err}",
                        self.port
                    ));
                    return;
                }
                self.socket = Some(sock);
                self.bind_error = None;
                tracing::info!(port = self.port, "Cemuhook DSU motion server listening");
            }
            Err(err) => {
                self.bind_error = Some(format!(
                    "Couldn't bind DSU server on 127.0.0.1:{} ({err}). Another DSU app (like BetterJoy or DS4Windows) may already be using that port.",
                    self.port
                ));
            }
        }
    }

    /// Update slot states, drain any incoming DSU requests, and push fresh
    /// controller+motion packets to all active subscribers.
    pub fn poll_and_push(&mut self, new_slots: [DsuSlotState; MAX_SLOTS]) {
        self.slots = new_slots;
        if self.socket.is_none() {
            return;
        }
        self.drain_requests();
        self.prune_subscribers();
        self.push_to_subscribers();
    }

    fn drain_requests(&mut self) {
        let Some(sock) = self.socket.as_ref() else {
            return;
        };
        let mut buf = [0u8; 256];
        let mut pending: Vec<(SocketAddr, Vec<u8>)> = Vec::new();
        for _ in 0..32 {
            match sock.recv_from(&mut buf) {
                Ok((len, addr)) if len >= 20 => {
                    pending.push((addr, buf[..len].to_vec()));
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        for (addr, data) in pending {
            self.handle_packet(addr, &data);
        }
    }

    fn handle_packet(&mut self, addr: SocketAddr, data: &[u8]) {
        if data.len() < 20 || data[0..4] != DSU_MAGIC_CLIENT {
            return;
        }
        if !verify_crc32(data) {
            return;
        }
        let msg_type = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
        match msg_type {
            MSG_VERSION => {
                let packet = build_version_packet();
                if let Some(sock) = &self.socket {
                    let _ = sock.send_to(&packet, addr);
                }
            }
            MSG_PORTS => {
                if data.len() < 24 {
                    return;
                }
                let count = i32::from_le_bytes([data[20], data[21], data[22], data[23]])
                    .clamp(0, MAX_SLOTS as i32) as usize;
                for i in 0..count {
                    let Some(&slot) = data.get(24 + i) else {
                        break;
                    };
                    if (slot as usize) < MAX_SLOTS {
                        let packet = build_port_info_packet(slot, &self.slots[slot as usize]);
                        if let Some(sock) = &self.socket {
                            let _ = sock.send_to(&packet, addr);
                        }
                    }
                }
            }
            MSG_DATA => {
                let flags = data.get(20).copied().unwrap_or(0);
                let slot = data.get(21).copied().unwrap_or(0);
                let mut mac = [0u8; 6];
                if data.len() >= 28 {
                    mac.copy_from_slice(&data[22..28]);
                }
                self.subscribers.insert(
                    addr,
                    Subscription {
                        flags,
                        slot,
                        mac,
                        last_seen: Instant::now(),
                    },
                );
            }
            _ => {}
        }
    }

    fn prune_subscribers(&mut self) {
        self.subscribers
            .retain(|_, sub| sub.last_seen.elapsed() < CLIENT_TIMEOUT);
    }

    fn push_to_subscribers(&mut self) {
        if self.subscribers.is_empty() {
            return;
        }
        let Some(sock) = &self.socket else {
            return;
        };
        let timestamp_us = self.started_at.elapsed().as_micros() as u64;
        for slot_idx in 0..MAX_SLOTS {
            let slot_state = &self.slots[slot_idx];
            if !slot_state.connected {
                continue;
            }
            self.packet_counters[slot_idx] = self.packet_counters[slot_idx].wrapping_add(1);
            let packet = build_data_packet(
                slot_idx as u8,
                slot_state,
                self.packet_counters[slot_idx],
                timestamp_us,
            );
            for (addr, sub) in &self.subscribers {
                if sub.matches(slot_idx as u8, slot_state.mac) {
                    let _ = sock.send_to(&packet, addr);
                }
            }
        }
    }
}

/// Build a deterministic synthetic 6-byte locally-administered MAC for a DSU slot
/// so emulators can distinguish controllers without exposing real hardware MACs.
pub fn synthetic_mac(seed: &str, slot: u8) -> [u8; 6] {
    let mut hash: u32 = 0x811C_9DC5 ^ u32::from(slot);
    for b in seed.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let bytes = hash.to_le_bytes();
    // Set locally-administered bit (0x02), clear multicast bit (0x01).
    [0x02, 0x4A, bytes[0], bytes[1], bytes[2], bytes[3]]
}

/// Build a `DsuSlotState` from a `GamepadState`, optional calibrated IMU, and metadata.
#[allow(clippy::too_many_arguments)]
pub fn slot_from_gamepad(
    seed: &str,
    slot: u8,
    link: Link,
    battery: u8,
    charging: bool,
    capture: bool,
    gamepad: GamepadState,
    imu: Option<ImuReading>,
) -> DsuSlotState {
    DsuSlotState {
        connected: true,
        link,
        mac: synthetic_mac(seed, slot),
        battery,
        charging,
        gamepad,
        capture,
        imu,
    }
}

/// Helper to build a `DsuSlotState` from a single `ControllerInput`.
#[allow(dead_code)]
pub fn slot_from_controller(
    controller: &ControllerInput,
    slot: u8,
    gamepad: GamepadState,
    imu: Option<ImuReading>,
) -> DsuSlotState {
    slot_from_gamepad(
        &controller.key,
        slot,
        controller.link,
        controller.battery,
        controller.charging,
        controller.buttons.capture,
        gamepad,
        imu,
    )
}

fn dsu_battery_byte(battery: u8, charging: bool) -> u8 {
    if charging {
        return 0xEE;
    }
    match battery {
        8.. => 0x05,
        6..=7 => 0x04,
        4..=5 => 0x03,
        2..=3 => 0x02,
        1 => 0x01,
        0 => 0x00,
    }
}

fn dsu_connection_byte(link: Link) -> u8 {
    match link {
        Link::Usb => 0x01,
        Link::Bluetooth | Link::Unknown => 0x02,
    }
}

fn write_header(buf: &mut [u8], msg_type: u32) {
    let payload_len = (buf.len() - 16) as u16;
    buf[0..4].copy_from_slice(&DSU_MAGIC_SERVER);
    buf[4..6].copy_from_slice(&DSU_PROTOCOL_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&payload_len.to_le_bytes());
    buf[8..12].fill(0);
    buf[12..16].copy_from_slice(&DSU_SERVER_ID.to_le_bytes());
    buf[16..20].copy_from_slice(&msg_type.to_le_bytes());
}

fn finalize_crc32(buf: &mut [u8]) {
    buf[8..12].fill(0);
    let crc = crc32_ieee(buf);
    buf[8..12].copy_from_slice(&crc.to_le_bytes());
}

fn verify_crc32(data: &[u8]) -> bool {
    if data.len() < 16 {
        return false;
    }
    let expected = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let mut copy = data.to_vec();
    copy[8..12].fill(0);
    crc32_ieee(&copy) == expected
}

fn write_slot_prefix(buf: &mut [u8], slot: u8, state: &DsuSlotState) {
    buf[20] = slot;
    if state.connected {
        buf[21] = 2; // connected
        buf[22] = 2; // full gyro model
        buf[23] = dsu_connection_byte(state.link);
        buf[24..30].copy_from_slice(&state.mac);
        buf[30] = dsu_battery_byte(state.battery, state.charging);
    } else {
        buf[21..31].fill(0);
    }
}

pub fn build_version_packet() -> [u8; 22] {
    let mut buf = [0u8; 22];
    write_header(&mut buf, MSG_VERSION);
    buf[20..22].copy_from_slice(&DSU_PROTOCOL_VERSION.to_le_bytes());
    finalize_crc32(&mut buf);
    buf
}

pub fn build_port_info_packet(slot: u8, state: &DsuSlotState) -> [u8; 32] {
    let mut buf = [0u8; 32];
    write_header(&mut buf, MSG_PORTS);
    write_slot_prefix(&mut buf, slot, state);
    buf[31] = 0;
    finalize_crc32(&mut buf);
    buf
}

fn axis_to_dsu_u8(value: i16) -> u8 {
    (((i32::from(value) + 32768) * 255 + 32767) / 65535).clamp(0, 255) as u8
}

pub fn build_data_packet(
    slot: u8,
    state: &DsuSlotState,
    packet_num: u32,
    timestamp_us: u64,
) -> [u8; 100] {
    let mut buf = [0u8; 100];
    write_header(&mut buf, MSG_DATA);
    write_slot_prefix(&mut buf, slot, state);
    buf[31] = u8::from(state.connected);
    buf[32..36].copy_from_slice(&packet_num.to_le_bytes());

    let g = &state.gamepad;
    let mut b1 = 0u8;
    if g.buttons & BACK != 0 {
        b1 |= 1 << 0;
    }
    if g.buttons & LTHUMB != 0 {
        b1 |= 1 << 1;
    }
    if g.buttons & RTHUMB != 0 {
        b1 |= 1 << 2;
    }
    if g.buttons & START != 0 {
        b1 |= 1 << 3;
    }
    if g.buttons & UP != 0 {
        b1 |= 1 << 4;
    }
    if g.buttons & RIGHT != 0 {
        b1 |= 1 << 5;
    }
    if g.buttons & DOWN != 0 {
        b1 |= 1 << 6;
    }
    if g.buttons & LEFT != 0 {
        b1 |= 1 << 7;
    }
    buf[36] = b1;

    let mut b2 = 0u8;
    if g.left_trigger > 0 {
        b2 |= 1 << 0;
    }
    if g.right_trigger > 0 {
        b2 |= 1 << 1;
    }
    if g.buttons & LB != 0 {
        b2 |= 1 << 2;
    }
    if g.buttons & RB != 0 {
        b2 |= 1 << 3;
    }
    if g.buttons & Y != 0 {
        b2 |= 1 << 4; // Triangle
    }
    if g.buttons & B != 0 {
        b2 |= 1 << 5; // Circle
    }
    if g.buttons & A != 0 {
        b2 |= 1 << 6; // Cross
    }
    if g.buttons & X != 0 {
        b2 |= 1 << 7; // Square
    }
    buf[37] = b2;
    buf[38] = u8::from(g.buttons & GUIDE != 0);
    buf[39] = u8::from(state.capture);

    // Sticks: DSU uses 0..255 with 255 = UP / RIGHT.
    buf[40] = axis_to_dsu_u8(g.thumb_lx);
    buf[41] = axis_to_dsu_u8(g.thumb_ly);
    buf[42] = axis_to_dsu_u8(g.thumb_rx);
    buf[43] = axis_to_dsu_u8(g.thumb_ry);

    // Analog button pressures (D-Left, D-Down, D-Right, D-Up, Square, Cross, Circle, Triangle, R1, L1, R2, L2)
    let press = |cond: bool| if cond { 0xFF } else { 0x00 };
    buf[44] = press(g.buttons & LEFT != 0);
    buf[45] = press(g.buttons & DOWN != 0);
    buf[46] = press(g.buttons & RIGHT != 0);
    buf[47] = press(g.buttons & UP != 0);
    buf[48] = press(g.buttons & X != 0);
    buf[49] = press(g.buttons & A != 0);
    buf[50] = press(g.buttons & B != 0);
    buf[51] = press(g.buttons & Y != 0);
    buf[52] = press(g.buttons & RB != 0);
    buf[53] = press(g.buttons & LB != 0);
    buf[54] = g.right_trigger;
    buf[55] = g.left_trigger;

    // Motion timestamp (microseconds) + calibrated accel (g) and gyro (deg/s)
    buf[68..76].copy_from_slice(&timestamp_us.to_le_bytes());
    let (accel, gyro) = state
        .imu
        .map(ImuReading::to_dsu)
        .unwrap_or(([0.0, 1.0, 0.0], [0.0, 0.0, 0.0]));
    buf[76..80].copy_from_slice(&accel[0].to_le_bytes());
    buf[80..84].copy_from_slice(&accel[1].to_le_bytes());
    buf[84..88].copy_from_slice(&accel[2].to_le_bytes());
    buf[88..92].copy_from_slice(&gyro[0].to_le_bytes());
    buf[92..96].copy_from_slice(&gyro[1].to_le_bytes());
    buf[96..100].copy_from_slice(&gyro[2].to_le_bytes());

    finalize_crc32(&mut buf);
    buf
}

/// Standard IEEE 802.3 CRC32 (polynomial `0xEDB88320`).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_standard_ieee_test_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn version_and_data_packets_pass_crc_and_have_exact_lengths() {
        let ver = build_version_packet();
        assert_eq!(ver.len(), 22);
        assert_eq!(&ver[0..4], b"DSUS");
        assert!(verify_crc32(&ver));

        let slot = slot_from_gamepad(
            "test-jc",
            0,
            Link::Bluetooth,
            8,
            false,
            true,
            GamepadState {
                buttons: A | UP,
                left_trigger: 255,
                right_trigger: 0,
                thumb_lx: i16::MAX,
                thumb_ly: 0,
                thumb_rx: 0,
                thumb_ry: 0,
            },
            Some(ImuReading {
                accel_g: [0.0, 1.0, 0.0],
                gyro_dps: [12.5, -3.0, 1.5],
            }),
        );
        let data = build_data_packet(0, &slot, 42, 123_456);
        assert_eq!(data.len(), 100);
        assert!(verify_crc32(&data));
        assert_eq!(u32::from_le_bytes(data[32..36].try_into().unwrap()), 42);
        assert_eq!(data[39], 1); // capture
        assert_eq!(data[40], 255); // left_stick_x max
        assert_eq!(u64::from_le_bytes(data[68..76].try_into().unwrap()), 123_456);
        assert!((f32::from_le_bytes(data[88..92].try_into().unwrap()) - 12.5).abs() < 1e-4);
    }

    #[test]
    fn udp_loopback_responds_to_version_and_streams_subscribed_slot() {
        // Bind to an ephemeral port so tests never collide with a running DSU server.
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = sock.local_addr().unwrap().port();
        sock.set_nonblocking(true).unwrap();

        let mut server = DsuServer::new(port);
        server.socket = Some(sock);

        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(250)))
            .unwrap();

        // Send DSUC subscribe-all request (0x100002, flags=0)
        let mut req = [0u8; 28];
        req[0..4].copy_from_slice(b"DSUC");
        req[4..6].copy_from_slice(&DSU_PROTOCOL_VERSION.to_le_bytes());
        req[6..8].copy_from_slice(&(12u16).to_le_bytes());
        req[12..16].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        req[16..20].copy_from_slice(&MSG_DATA.to_le_bytes());
        finalize_crc32(&mut req);
        client.send_to(&req, ("127.0.0.1", port)).unwrap();

        let mut slots: [DsuSlotState; MAX_SLOTS] = std::array::from_fn(|_| DsuSlotState::default());
        slots[0] = slot_from_gamepad(
            "jc-r",
            0,
            Link::Bluetooth,
            6,
            false,
            false,
            GamepadState::default(),
            Some(ImuReading {
                accel_g: [0.0, 1.0, 0.0],
                gyro_dps: [5.0, 0.0, 0.0],
            }),
        );
        server.poll_and_push(slots);
        assert_eq!(server.client_count(), 1);

        let mut reply = [0u8; 128];
        let (len, _) = client.recv_from(&mut reply).unwrap();
        assert_eq!(len, 100);
        assert!(verify_crc32(&reply[..len]));
        assert_eq!(&reply[0..4], b"DSUS");
    }
}
