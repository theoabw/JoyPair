//! Pure-Rust, OS-independent Bluetooth Classic HCI + SSP + L2CAP + Joy-Con
//! HID host state machine.
//!
//! Encodes the hardware-verified reconnection recipe for Nintendo Joy-Cons:
//! - Accept incoming connections with `role = 0x01` (Remain Slave — no forced
//!   baseband Role Switch).
//! - Default & per-connection Link Policy `0x0000` (no Sniff, no Role Switch).
//! - Passive Interlaced Page Scan `(0x0080, 0x0024)` (spec-compliant
//!   `window <= interval / 2`) with Inquiry Scan disabled when not pairing.
//! - Wait for Joy-Con's incoming `PSM 0x0013` (HID Interrupt) after `PSM 0x0011`
//!   (HID Control) finishes configuring.
//! - Full 49-byte `OUTPUT 0x01` setup including `0x08 0x00` (Fast Connect / SLEEP).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

use super::{
    BdAddr, DirectHciEvent, HciInbound, HciTransport, LinkKey,
    l2cap::{
        self, AclReassembler, CID_SIGNALING, DEFAULT_LOCAL_MTU, JoyConHidPacket, PSM_HID_CONTROL,
        PSM_HID_INTERRUPT, SIG_CONF_REQ, SIG_CONF_RSP, SIG_CONN_REQ, SIG_CONN_RSP, SIG_DISCONN_REQ,
        SIG_DISCONN_RSP, SIG_INFO_REQ,
    },
    store::KeyStore,
};
use crate::{
    bluetooth::Side,
    input::{ControllerKind, ImuCalibration, StickCalibration},
};

const SPI_READ: u8 = 0x10;
// Read the adjacent left and right stick records together, plus factory/user
// 6-axis IMU calibration. User records each start with a two-byte validity marker.
const FACTORY_STICKS: [u8; 5] = [0x3D, 0x60, 0, 0, 18];
const USER_STICKS: [u8; 5] = [0x10, 0x80, 0, 0, 22];
const FACTORY_IMU: [u8; 5] = [0x20, 0x60, 0, 0, 24];
const USER_IMU: [u8; 5] = [0x26, 0x80, 0, 0, 26];

fn decode_user_stick(side: Side, record: &[u8]) -> Option<StickCalibration> {
    StickCalibration::decode(side, record.strip_prefix(&[0xB2, 0xA1])?)
}

fn decode_user_imu(record: &[u8]) -> Option<ImuCalibration> {
    ImuCalibration::decode(record.strip_prefix(&[0xB2, 0xA1])?)
}

// HCI Command Opcodes
pub const OPCODE_INQUIRY: u16 = 0x0401;
pub const OPCODE_INQUIRY_CANCEL: u16 = 0x0402;
pub const OPCODE_CREATE_CONNECTION: u16 = 0x0405;
pub const OPCODE_DISCONNECT: u16 = 0x0406;
pub const OPCODE_ACCEPT_CONNECTION_REQUEST: u16 = 0x0409;
pub const OPCODE_REJECT_CONNECTION_REQUEST: u16 = 0x040A;
pub const OPCODE_LINK_KEY_REQUEST_REPLY: u16 = 0x040B;
pub const OPCODE_LINK_KEY_REQUEST_NEG_REPLY: u16 = 0x040C;
pub const OPCODE_AUTHENTICATION_REQUESTED: u16 = 0x0411;
pub const OPCODE_SET_CONNECTION_ENCRYPTION: u16 = 0x0413;
pub const OPCODE_IO_CAPABILITY_REQUEST_REPLY: u16 = 0x042B;
pub const OPCODE_USER_CONFIRMATION_REQUEST_REPLY: u16 = 0x042C;

pub const OPCODE_WRITE_LINK_POLICY_SETTINGS: u16 = 0x080D;
pub const OPCODE_WRITE_DEFAULT_LINK_POLICY_SETTINGS: u16 = 0x080F;

pub const OPCODE_SET_EVENT_MASK: u16 = 0x0C01;
pub const OPCODE_RESET: u16 = 0x0C03;
pub const OPCODE_WRITE_SCAN_ENABLE: u16 = 0x0C1A;
pub const OPCODE_WRITE_PAGE_SCAN_ACTIVITY: u16 = 0x0C1C;
pub const OPCODE_WRITE_AUTOMATIC_FLUSH_TIMEOUT: u16 = 0x0C28;
pub const OPCODE_WRITE_LINK_SUPERVISION_TIMEOUT: u16 = 0x0C37;
pub const OPCODE_WRITE_PAGE_SCAN_TYPE: u16 = 0x0C47;
pub const OPCODE_WRITE_SIMPLE_PAIRING_MODE: u16 = 0x0C56;

pub const OPCODE_READ_LOCAL_VERSION_INFO: u16 = 0x1001;
pub const OPCODE_READ_BD_ADDR: u16 = 0x1009;

// HCI Event Codes
pub const EVT_INQUIRY_COMPLETE: u8 = 0x01;
pub const EVT_INQUIRY_RESULT: u8 = 0x02;
pub const EVT_CONNECTION_COMPLETE: u8 = 0x03;
pub const EVT_CONNECTION_REQUEST: u8 = 0x04;
pub const EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
pub const EVT_AUTHENTICATION_COMPLETE: u8 = 0x06;
pub const EVT_ENCRYPTION_CHANGE: u8 = 0x08;
pub const EVT_COMMAND_COMPLETE: u8 = 0x0E;
pub const EVT_COMMAND_STATUS: u8 = 0x0F;
pub const EVT_HARDWARE_ERROR: u8 = 0x10;
pub const EVT_ROLE_CHANGE: u8 = 0x12;
pub const EVT_NUMBER_OF_COMPLETED_PACKETS: u8 = 0x13;
pub const EVT_MODE_CHANGE: u8 = 0x14;
pub const EVT_LINK_KEY_REQUEST: u8 = 0x17;
pub const EVT_LINK_KEY_NOTIFICATION: u8 = 0x18;
pub const EVT_INQUIRY_RESULT_WITH_RSSI: u8 = 0x22;
pub const EVT_EXTENDED_INQUIRY_RESULT: u8 = 0x2F;
pub const EVT_IO_CAPABILITY_REQUEST: u8 = 0x31;
pub const EVT_USER_CONFIRMATION_REQUEST: u8 = 0x33;

/// Match Joy-Con / Pro Controller Class of Device: Major=Peripheral (5),
/// Minor=Gamepad (8), ignoring service bits (`0x000508`, `0x002508`).
pub fn is_gamepad_cod(cod: u32) -> bool {
    (cod & 0x001F3C) == 0x000508
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct L2capChannel {
    local_cid: u16,
    remote_cid: u16,
    local_conf_done: bool,
    remote_conf_done: bool,
}

impl L2capChannel {
    fn is_open(&self) -> bool {
        self.local_cid != 0
            && self.remote_cid != 0
            && self.local_conf_done
            && self.remote_conf_done
    }
}

#[derive(Debug)]
struct Connection {
    handle: u16,
    addr: BdAddr,
    outgoing: bool,
    encrypted: bool,
    kind: ControllerKind,
    kind_confirmed: bool,
    control: L2capChannel,
    interrupt: L2capChannel,
    ctrl_opened_at: Option<Instant>,
    stall_disconnect_sent: bool,
    hid_ready: bool,
    reassembler: AclReassembler,
    packet_num: u8,
    setup_queue: VecDeque<(u8, Vec<u8>)>,
    /// Currently in-flight setup subcommand: `(subcmd, args, sent_at, attempts)`.
    inflight_subcmd: Option<(u8, Vec<u8>, Instant, u8)>,
    last_ack_at: Option<Instant>,
    wake_started: Option<Instant>,
    player_led: u8,
    left_calibration: Option<StickCalibration>,
    right_calibration: Option<StickCalibration>,
    imu_calibration: Option<ImuCalibration>,
    /// Unacknowledged host-to-controller ACL TX packets on this handle, tracked
    /// via `EVT_NUMBER_OF_COMPLETED_PACKETS` (0x13) so rumble bursts never
    /// overflow small adapter USB Bulk OUT FIFOs (e.g. RTL8761B).
    in_flight_acl: u16,
    last_acl_tx_at: Option<Instant>,
}

impl Connection {
    fn new(
        handle: u16,
        addr: BdAddr,
        outgoing: bool,
        known_kind: Option<ControllerKind>,
        wake_started: Option<Instant>,
        player_led: u8,
    ) -> Self {
        Self {
            handle,
            addr,
            outgoing,
            encrypted: false,
            kind: known_kind.unwrap_or(ControllerKind::JoyConLeft),
            kind_confirmed: known_kind.is_some(),
            control: L2capChannel::default(),
            interrupt: L2capChannel::default(),
            ctrl_opened_at: None,
            stall_disconnect_sent: false,
            hid_ready: false,
            reassembler: AclReassembler::default(),
            packet_num: 0,
            setup_queue: VecDeque::new(),
            inflight_subcmd: None,
            last_ack_at: None,
            wake_started,
            player_led,
            left_calibration: None,
            right_calibration: None,
            imu_calibration: None,
            in_flight_acl: 0,
            last_acl_tx_at: None,
        }
    }

    fn has_pending_setup(&self) -> bool {
        self.hid_ready && (!self.setup_queue.is_empty() || self.inflight_subcmd.is_some())
    }

    fn enqueue_joycon_setup(&mut self) {
        self.setup_queue.clear();
        self.inflight_subcmd = None;
        self.last_ack_at = None;
        // 1. Request device info (0x02) to confirm Left/Right/Pro for any MAC.
        self.setup_queue.push_back((0x02, Vec::new()));
        // 2. Standard 60Hz full input report mode (0x03 0x30).
        self.setup_queue.push_back((0x03, vec![0x30]));
        // 3. Enable IMU (0x40 0x01).
        self.setup_queue.push_back((0x40, vec![0x01]));
        // 4. Enable vibration (0x48 0x01).
        self.setup_queue.push_back((0x48, vec![0x01]));
        // 5. Player LEDs (0x30 <mask>).
        self.setup_queue.push_back((0x30, vec![self.player_led]));
        // 6. Enable Triggered Broadcom Fast Connect & SLEEP (0x08 0x00).
        self.setup_queue.push_back((0x08, vec![0x00]));
        self.setup_queue
            .push_back((SPI_READ, FACTORY_STICKS.to_vec()));
        self.setup_queue.push_back((SPI_READ, USER_STICKS.to_vec()));
        self.setup_queue
            .push_back((SPI_READ, FACTORY_IMU.to_vec()));
        self.setup_queue.push_back((SPI_READ, USER_IMU.to_vec()));
    }

    fn apply_spi_calibration_reply(&mut self, data: &[u8]) {
        if let Some(block) = data
            .strip_prefix(&FACTORY_STICKS)
            .and_then(|block| block.get(..18))
        {
            self.left_calibration = StickCalibration::decode(Side::Left, &block[..9]);
            self.right_calibration = StickCalibration::decode(Side::Right, &block[9..]);
        } else if let Some(block) = data
            .strip_prefix(&USER_STICKS)
            .and_then(|block| block.get(..22))
        {
            self.left_calibration =
                decode_user_stick(Side::Left, &block[..11]).or(self.left_calibration);
            self.right_calibration =
                decode_user_stick(Side::Right, &block[11..]).or(self.right_calibration);
        } else if let Some(block) = data
            .strip_prefix(&FACTORY_IMU)
            .and_then(|block| block.get(..24))
        {
            self.imu_calibration = ImuCalibration::decode(block).or(self.imu_calibration);
        } else if let Some(block) = data
            .strip_prefix(&USER_IMU)
            .and_then(|block| block.get(..26))
        {
            self.imu_calibration = decode_user_imu(block).or(self.imu_calibration);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitPhase {
    Reset,
    SetEventMask,
    ReadBdAddr,
    WriteSsp,
    WriteDefaultLinkPolicy,
    WritePageScanType,
    WritePageScanActivity,
    WriteScanEnable,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScanMode {
    /// Inquiry + Page Scan (`0x03`), fast interlaced.
    Pairing,
    /// Page Scan (`0x02`), fast interlaced (0x0080 / 0x0024) for ~210 ms wakes.
    FastWake,
    /// Page Scan (`0x02`), light standard (0x0200 / 0x0012, ~3.5% duty cycle)
    /// when multiple controllers are already active so active links aren't starved.
    LightWake,
    /// Page & Inquiry Scan off (`0x00`, 0% radio overhead) when all paired
    /// controllers are already connected and playing.
    Playing,
}

/// Core Bluetooth Classic HCI + L2CAP + Joy-Con host.
pub struct HciHost {
    init_phase: InitPhase,
    scan_mode: ScanMode,
    /// Whether the adapter currently has Fast Interlaced Page Scan parameters
    /// (`0x01`, `0x0080 / 0x0024`) programmed, as opposed to `LightWake`
    /// standard parameters (`0x00`, `0x0200 / 0x0012`).
    fast_page_scan_params: bool,
    local_addr: Option<BdAddr>,
    store: KeyStore,
    load_store_from_disk: bool,
    pairing_enabled: bool,
    merge_joycons: bool,
    inquiry_active: bool,
    connecting_addrs: HashSet<BdAddr>,
    rejected_pairing_keys: HashSet<BdAddr>,
    pending_wake_start: HashMap<BdAddr, Instant>,
    connections: HashMap<u16, Connection>,
    /// ACL packets received on Bulk IN before `EVT_CONNECTION_COMPLETE` arrived
    /// on Interrupt IN (USB endpoint ordering race during simultaneous wakes).
    early_acl: HashMap<u16, Vec<Vec<u8>>>,
    next_local_cid: u16,
    next_sig_ident: u8,
    events: VecDeque<DirectHciEvent>,
}

impl HciHost {
    /// Create a host backed by the persistent per-adapter `KeyStore` on disk.
    pub fn new(pairing_enabled: bool) -> Self {
        Self {
            init_phase: InitPhase::Reset,
            scan_mode: if pairing_enabled {
                ScanMode::Pairing
            } else {
                ScanMode::FastWake
            },
            fast_page_scan_params: true,
            local_addr: None,
            store: KeyStore::in_memory(),
            load_store_from_disk: true,
            pairing_enabled,
            merge_joycons: true,
            inquiry_active: false,
            connecting_addrs: HashSet::new(),
            rejected_pairing_keys: HashSet::new(),
            pending_wake_start: HashMap::new(),
            connections: HashMap::new(),
            early_acl: HashMap::new(),
            next_local_cid: 0x0040,
            next_sig_ident: 1,
            events: VecDeque::new(),
        }
    }

    /// Create a host with a supplied `KeyStore` (for unit tests).
    pub fn with_store(store: KeyStore, pairing_enabled: bool) -> Self {
        Self {
            store,
            load_store_from_disk: false,
            ..Self::new(pairing_enabled)
        }
    }

    pub fn local_addr(&self) -> Option<BdAddr> {
        self.local_addr
    }

    pub fn is_ready(&self) -> bool {
        self.init_phase == InitPhase::Ready
    }

    /// Configure whether Left + Right Joy-Con pairs share a player slot (P1 = LED 1
    /// on both halves, matching Nintendo Switch behavior) or get separate player LEDs.
    /// If controllers are already connected, updates their player LEDs immediately.
    pub fn set_merge_joycons(
        &mut self,
        transport: &mut dyn HciTransport,
        merge: bool,
    ) -> Result<(), String> {
        if self.merge_joycons == merge {
            return Ok(());
        }
        self.merge_joycons = merge;
        let mut handles: Vec<u16> = self.connections.keys().copied().collect();
        handles.sort_unstable();
        for handle in handles {
            let Some(kind) = self.connections.get(&handle).map(|c| c.kind) else {
                continue;
            };
            let new_led = self.compute_player_led(handle, kind);
            if let Some(conn) = self.connections.get_mut(&handle)
                && conn.player_led != new_led
            {
                conn.player_led = new_led;
                if conn.hid_ready {
                    let mut updated_queued = false;
                    for (subcmd, args) in &mut conn.setup_queue {
                        if *subcmd == 0x30 {
                            *args = vec![new_led];
                            updated_queued = true;
                        }
                    }
                    if !updated_queued {
                        conn.setup_queue.push_back((0x30, vec![new_led]));
                    }
                }
            }
        }
        self.flush_setup_queues(transport)?;
        Ok(())
    }

    /// Compute the Nintendo Switch player LED bitmask (`0x01`=P1, `0x03`=P2,
    /// `0x07`=P3, `0x0F`=P4) for `handle` given its `kind`.
    fn compute_player_led(&self, handle: u16, kind: ControllerKind) -> u8 {
        let slot = if self.merge_joycons {
            match kind {
                ControllerKind::JoyConLeft | ControllerKind::JoyConRight => self
                    .connections
                    .iter()
                    .filter(|(h, c)| **h < handle && c.kind == kind)
                    .count(),
                ControllerKind::ProController => {
                    let lefts = self
                        .connections
                        .iter()
                        .filter(|(h, c)| **h < handle && c.kind == ControllerKind::JoyConLeft)
                        .count();
                    let rights = self
                        .connections
                        .iter()
                        .filter(|(h, c)| **h < handle && c.kind == ControllerKind::JoyConRight)
                        .count();
                    let pros = self
                        .connections
                        .iter()
                        .filter(|(h, c)| **h < handle && c.kind == ControllerKind::ProController)
                        .count();
                    lefts.max(rights) + pros
                }
            }
        } else {
            self.connections.keys().filter(|h| **h < handle).count()
        };
        match slot {
            0 => 0x01, // Player 1 (1 LED)
            1 => 0x03, // Player 2 (2 LEDs)
            2 => 0x07, // Player 3 (3 LEDs)
            _ => 0x0F, // Player 4 (4 LEDs)
        }
    }

    pub fn store(&self) -> &KeyStore {
        &self.store
    }

    /// Remove a stored controller link key from this adapter's `KeyStore`.
    pub fn forget_controller(&mut self, addr: BdAddr) -> Result<bool, String> {
        let removed = self.store.remove(addr)?;
        if removed {
            self.events.push_back(DirectHciEvent::Log(format!(
                "Removed stored Direct HCI link key for {addr}."
            )));
        }
        Ok(removed)
    }

    pub fn drain_events(&mut self) -> impl Iterator<Item = DirectHciEvent> + '_ {
        self.events.drain(..)
    }

    /// Kick off (or re-run) controller initialization (`HCI_Reset` onwards).
    pub fn start(&mut self, transport: &mut dyn HciTransport) -> Result<(), String> {
        self.init_phase = InitPhase::Reset;
        self.scan_mode = if self.pairing_enabled {
            ScanMode::Pairing
        } else {
            ScanMode::FastWake
        };
        self.fast_page_scan_params = true;
        self.inquiry_active = false;
        self.connecting_addrs.clear();
        self.pending_wake_start.clear();
        self.connections.clear();
        self.early_acl.clear();
        transport.send_cmd(OPCODE_RESET, &[])
    }

    /// Toggle pairing mode (Periodic Inquiry + Inquiry Scan).
    pub fn set_pairing_mode(
        &mut self,
        transport: &mut dyn HciTransport,
        enabled: bool,
    ) -> Result<(), String> {
        self.pairing_enabled = enabled;
        if !enabled {
            self.rejected_pairing_keys.clear();
        }
        if !self.is_ready() {
            return Ok(());
        }
        if enabled {
            self.update_scan_mode(transport)?;
            self.start_inquiry_if_needed(transport)?;
        } else {
            self.stop_inquiry_if_active(transport)?;
            self.update_scan_mode(transport)?;
        }
        Ok(())
    }

    fn desired_scan_mode(&self) -> ScanMode {
        if self.pairing_enabled {
            return ScanMode::Pairing;
        }
        let ready_count = self.connections.values().filter(|c| c.hid_ready).count();
        let stored_count = self.store.len();
        if stored_count > 0 && ready_count >= stored_count {
            ScanMode::Playing
        } else if ready_count >= 2 {
            ScanMode::LightWake
        } else {
            ScanMode::FastWake
        }
    }

    /// Adapt Page Scan duty cycle to active controller state. Fast Interlaced
    /// Page Scan (`0x0080 / 0x0024`) uses ~56% of radio airtime (great for ~210 ms
    /// wakes when idle, but starves active links and triggers LMP 0x22 timeouts
    /// on single-antenna dongles like RTL8761B if left on while playing).
    fn update_scan_mode(&mut self, transport: &mut dyn HciTransport) -> Result<(), String> {
        if !self.is_ready() {
            return Ok(());
        }
        let desired = self.desired_scan_mode();
        if desired == self.scan_mode {
            return Ok(());
        }
        self.scan_mode = desired;
        match desired {
            ScanMode::Playing => {
                transport.send_cmd(OPCODE_WRITE_SCAN_ENABLE, &[0x00])?;
            }
            ScanMode::LightWake => {
                // Standard (non-interlaced) 320 ms interval / 11.25 ms window (~3.5% duty cycle).
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_TYPE, &[0x00])?;
                let mut p = [0u8; 4];
                p[0..2].copy_from_slice(&0x0200u16.to_le_bytes());
                p[2..4].copy_from_slice(&0x0012u16.to_le_bytes());
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, &p)?;
                self.fast_page_scan_params = false;
                transport.send_cmd(OPCODE_WRITE_SCAN_ENABLE, &[0x02])?;
            }
            ScanMode::FastWake | ScanMode::Pairing => {
                if !self.fast_page_scan_params {
                    transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_TYPE, &[0x01])?;
                    let mut p = [0u8; 4];
                    p[0..2].copy_from_slice(&0x0080u16.to_le_bytes());
                    p[2..4].copy_from_slice(&0x0024u16.to_le_bytes());
                    transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, &p)?;
                    self.fast_page_scan_params = true;
                }
                let scan_byte = if desired == ScanMode::Pairing { 0x03 } else { 0x02 };
                transport.send_cmd(OPCODE_WRITE_SCAN_ENABLE, &[scan_byte])?;
            }
        }
        Ok(())
    }

    /// Send a lightweight `0x03 0x30` (Standard Full 60 Hz report mode) nudge
    /// to a connected controller that has gone briefly silent, in case it
    /// dropped out of continuous reporting without losing the ACL link.
    pub fn nudge_input_mode(
        &mut self,
        transport: &mut dyn HciTransport,
        addr: BdAddr,
    ) -> Result<bool, String> {
        let Some(conn) = self
            .connections
            .values_mut()
            .find(|c| c.addr == addr && c.hid_ready && c.interrupt.remote_cid != 0)
        else {
            return Ok(false);
        };
        let pkt_num = conn.packet_num;
        conn.packet_num = (conn.packet_num + 1) & 0x0F;
        let payload = l2cap::build_joycon_subcommand(pkt_num, 0x03, &[0x30]);
        let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
        transport.send_acl(conn.handle, 0x00, &frame)?;
        Ok(true)
    }

    /// Proactively disconnect a controller whose link has gone completely silent
    /// (e.g. wedged in a 30-second LMP timeout) so it can re-page immediately.
    pub fn disconnect_addr(
        &mut self,
        transport: &mut dyn HciTransport,
        addr: BdAddr,
    ) -> Result<bool, String> {
        let Some(handle) = self
            .connections
            .values()
            .find(|c| c.addr == addr)
            .map(|c| c.handle)
        else {
            return Ok(false);
        };
        let mut p = [0u8; 3];
        p[0..2].copy_from_slice(&handle.to_le_bytes());
        p[2] = 0x13; // Remote User Terminated Connection
        transport.send_cmd(OPCODE_DISCONNECT, &p)?;
        Ok(true)
    }

    /// Send Joy-Con sleep (`0x06 0x00`) to all currently connected controllers.
    pub fn sleep_all(&mut self, transport: &mut dyn HciTransport) -> Result<usize, String> {
        let handles: Vec<u16> = self
            .connections
            .values()
            .filter(|c| c.hid_ready && c.interrupt.remote_cid != 0)
            .map(|c| c.handle)
            .collect();
        let mut count = 0;
        for handle in handles {
            if let Some(conn) = self.connections.get_mut(&handle) {
                let pkt_num = conn.packet_num;
                conn.packet_num = (conn.packet_num + 1) & 0x0F;
                let payload = l2cap::build_joycon_subcommand(pkt_num, 0x06, &[0x00]);
                let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
                transport.send_acl(handle, 0x00, &frame)?;
                self.events.push_back(DirectHciEvent::Log(format!(
                    "Sent sleep (0x06 0x00) to {} ({})",
                    conn.kind.label(),
                    conn.addr
                )));
                count += 1;
            }
        }
        if count > 0 && matches!(self.scan_mode, ScanMode::Playing | ScanMode::LightWake) {
            // Re-enable Fast Interlaced Page Scan immediately so the sleeping
            // controllers can wake right back up on any button press.
            if !self.fast_page_scan_params {
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_TYPE, &[0x01])?;
                let mut p = [0u8; 4];
                p[0..2].copy_from_slice(&0x0080u16.to_le_bytes());
                p[2..4].copy_from_slice(&0x0024u16.to_le_bytes());
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, &p)?;
                self.fast_page_scan_params = true;
            }
            self.scan_mode = ScanMode::FastWake;
            transport.send_cmd(OPCODE_WRITE_SCAN_ENABLE, &[0x02])?;
        }
        Ok(count)
    }

    /// Wait for the first inbound packet (up to `timeout_ms`), then drain any
    /// additional already-queued packets without blocking so multi-fragment ACL
    /// frames and simultaneous dual Joy-Con reports never build up a backlog.
    pub fn step(
        &mut self,
        transport: &mut dyn HciTransport,
        timeout_ms: u32,
    ) -> Result<(), String> {
        const MAX_PACKETS_PER_STEP: usize = 32;
        if let Some(packet) = transport.poll_packet(timeout_ms)? {
            match packet {
                HciInbound::Event(evt) => self.handle_event(transport, &evt)?,
                HciInbound::Acl(acl) => self.handle_acl(transport, &acl)?,
            }
            for _ in 1..MAX_PACKETS_PER_STEP {
                let Some(next) = transport.poll_packet(0)? else {
                    break;
                };
                match next {
                    HciInbound::Event(evt) => self.handle_event(transport, &evt)?,
                    HciInbound::Acl(acl) => self.handle_acl(transport, &acl)?,
                }
            }
        }
        self.flush_setup_queues(transport)?;
        Ok(())
    }

    fn alloc_cid(&mut self) -> u16 {
        let cid = self.next_local_cid;
        self.next_local_cid = self.next_local_cid.wrapping_add(1);
        if self.next_local_cid < 0x0040 {
            self.next_local_cid = 0x0040;
        }
        cid
    }

    fn alloc_ident(&mut self) -> u8 {
        let id = self.next_sig_ident;
        self.next_sig_ident = self.next_sig_ident.wrapping_add(1);
        if self.next_sig_ident == 0 {
            self.next_sig_ident = 1;
        }
        id
    }

    fn start_inquiry_if_needed(&mut self, transport: &mut dyn HciTransport) -> Result<(), String> {
        if !self.is_ready()
            || !self.pairing_enabled
            || self.inquiry_active
            || !self.connecting_addrs.is_empty()
            || self
                .connections
                .values()
                .any(|c| !c.hid_ready || c.has_pending_setup())
        {
            return Ok(());
        }
        // Standard HCI_Inquiry (0x0401) — universally supported across all
        // Bluetooth Classic controllers (including RTL8851BE, RTL8761B, Intel, CSR).
        // LAP=0x9E8B33 (GIAC), Inquiry_Length=4 (~5.12s), Num_Responses=0 (unlimited).
        // Automatically restarted on EVT_INQUIRY_COMPLETE while pairing is active.
        let params: [u8; 5] = [
            0x33, 0x8B, 0x9E, // GIAC LAP (LE)
            4,                // inquiry length (4 * 1.28s = 5.12s)
            0,                // unlimited responses
        ];
        transport.send_cmd(OPCODE_INQUIRY, &params)?;
        self.inquiry_active = true;
        self.events
            .push_back(DirectHciEvent::Log("Inquiry scan started (hold SYNC on Joy-Con to pair).".into()));
        Ok(())
    }

    fn stop_inquiry_if_active(&mut self, transport: &mut dyn HciTransport) -> Result<(), String> {
        if self.inquiry_active {
            transport.send_cmd(OPCODE_INQUIRY_CANCEL, &[])?;
            self.inquiry_active = false;
        }
        Ok(())
    }

    fn handle_event(
        &mut self,
        transport: &mut dyn HciTransport,
        evt: &[u8],
    ) -> Result<(), String> {
        if evt.len() < 2 {
            return Ok(());
        }
        let code = evt[0];
        let params = &evt[2..];

        match code {
            EVT_COMMAND_COMPLETE => self.handle_command_complete(transport, params)?,
            EVT_COMMAND_STATUS => {
                if params.len() >= 4 {
                    let status = params[0];
                    let opcode = u16::from_le_bytes([params[2], params[3]]);
                    if status != 0 {
                        self.events.push_back(DirectHciEvent::Log(format!(
                            "HCI Command Status error: opcode=0x{opcode:04X} status=0x{status:02X}"
                        )));
                        if opcode == OPCODE_CREATE_CONNECTION {
                            self.connecting_addrs.clear();
                            self.start_inquiry_if_needed(transport)?;
                        }
                    }
                }
            }
            EVT_INQUIRY_RESULT => self.handle_inquiry_result(transport, params, false)?,
            EVT_INQUIRY_RESULT_WITH_RSSI => self.handle_inquiry_result(transport, params, true)?,
            EVT_EXTENDED_INQUIRY_RESULT => self.handle_extended_inquiry_result(transport, params)?,
            EVT_INQUIRY_COMPLETE => {
                self.inquiry_active = false;
                self.start_inquiry_if_needed(transport)?;
            }
            EVT_CONNECTION_REQUEST => self.handle_connection_request(transport, params)?,
            EVT_CONNECTION_COMPLETE => self.handle_connection_complete(transport, params)?,
            EVT_DISCONNECTION_COMPLETE => self.handle_disconnection_complete(transport, params)?,
            EVT_LINK_KEY_REQUEST => self.handle_link_key_request(transport, params)?,
            EVT_LINK_KEY_NOTIFICATION => self.handle_link_key_notification(params)?,
            EVT_IO_CAPABILITY_REQUEST => self.handle_io_cap_request(transport, params)?,
            EVT_USER_CONFIRMATION_REQUEST => self.handle_user_confirm_request(transport, params)?,
            EVT_AUTHENTICATION_COMPLETE => self.handle_auth_complete(transport, params)?,
            EVT_ENCRYPTION_CHANGE => self.handle_encryption_change(transport, params)?,
            EVT_HARDWARE_ERROR if !params.is_empty() => {
                self.events.push_back(DirectHciEvent::Log(format!(
                    "HCI Hardware Error: code=0x{:02X}",
                    params[0]
                )));
            }
            EVT_ROLE_CHANGE if params.len() >= 8 => {
                let status = params[0];
                let mut le = [0u8; 6];
                le.copy_from_slice(&params[1..7]);
                let addr = BdAddr::from_le_bytes(le);
                let role = if params[7] == 0x00 { "Master" } else { "Slave" };
                self.events.push_back(DirectHciEvent::Log(format!(
                    "Role change for {addr}: {role} (status=0x{status:02X})"
                )));
            }
            EVT_MODE_CHANGE if params.len() >= 6 => {
                let status = params[0];
                let handle = u16::from_le_bytes([params[1], params[2]]) & 0x0FFF;
                let mode = params[3];
                self.events.push_back(DirectHciEvent::Log(format!(
                    "Mode change on h=0x{handle:04X}: mode=0x{mode:02X} (status=0x{status:02X})"
                )));
            }
            EVT_NUMBER_OF_COMPLETED_PACKETS => self.handle_num_completed_packets(params),
            _ => {}
        }
        Ok(())
    }

    fn handle_command_complete(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 4 {
            return Ok(());
        }
        let opcode = u16::from_le_bytes([params[1], params[2]]);
        let status = params[3];

        if status != 0 {
            self.events.push_back(DirectHciEvent::Log(format!(
                "HCI CmdComplete opcode=0x{opcode:04X} status=0x{status:02X}"
            )));
        }

        match (self.init_phase, opcode) {
            (InitPhase::Reset, OPCODE_RESET) => {
                // Enable all Classic + SSP + Encryption events (bits 0..61).
                let mask: [u8; 8] = 0x3FFF_FFFF_FFFF_FFFFu64.to_le_bytes();
                self.init_phase = InitPhase::SetEventMask;
                transport.send_cmd(OPCODE_SET_EVENT_MASK, &mask)?;
            }
            (InitPhase::SetEventMask, OPCODE_SET_EVENT_MASK) => {
                self.init_phase = InitPhase::ReadBdAddr;
                transport.send_cmd(OPCODE_READ_BD_ADDR, &[])?;
            }
            (InitPhase::ReadBdAddr, OPCODE_READ_BD_ADDR) if params.len() >= 10 => {
                let mut le = [0u8; 6];
                le.copy_from_slice(&params[4..10]);
                let local = BdAddr::from_le_bytes(le);
                self.local_addr = Some(local);
                if self.load_store_from_disk {
                    match KeyStore::load_for_adapter(local) {
                        Ok(loaded) => self.store = loaded,
                        Err(err) => {
                            self.events.push_back(DirectHciEvent::Log(format!(
                                "Warning: couldn't load saved link keys ({err}); starting fresh."
                            )));
                        }
                    }
                }
                self.init_phase = InitPhase::WriteSsp;
                transport.send_cmd(OPCODE_WRITE_SIMPLE_PAIRING_MODE, &[0x01])?;
            }
            (InitPhase::WriteSsp, OPCODE_WRITE_SIMPLE_PAIRING_MODE) => {
                // Disable Sniff Mode and Role Switch globally (hardware-verified 0/12 retries).
                self.init_phase = InitPhase::WriteDefaultLinkPolicy;
                transport.send_cmd(OPCODE_WRITE_DEFAULT_LINK_POLICY_SETTINGS, &[0x00, 0x00])?;
            }
            (InitPhase::WriteDefaultLinkPolicy, OPCODE_WRITE_DEFAULT_LINK_POLICY_SETTINGS) => {
                // Interlaced Page Scan (0x01).
                self.init_phase = InitPhase::WritePageScanType;
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_TYPE, &[0x01])?;
            }
            (InitPhase::WritePageScanType, OPCODE_WRITE_PAGE_SCAN_TYPE) => {
                // Spec-compliant interlaced Page Scan: 80ms interval (0x0080), 22.5ms window (0x0024).
                self.init_phase = InitPhase::WritePageScanActivity;
                let mut p = [0u8; 4];
                p[0..2].copy_from_slice(&0x0080u16.to_le_bytes());
                p[2..4].copy_from_slice(&0x0024u16.to_le_bytes());
                transport.send_cmd(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, &p)?;
            }
            (InitPhase::WritePageScanActivity, OPCODE_WRITE_PAGE_SCAN_ACTIVITY) => {
                self.init_phase = InitPhase::WriteScanEnable;
                let scan_mode = if self.pairing_enabled { 0x03 } else { 0x02 };
                transport.send_cmd(OPCODE_WRITE_SCAN_ENABLE, &[scan_mode])?;
            }
            (InitPhase::WriteScanEnable, OPCODE_WRITE_SCAN_ENABLE) => {
                self.init_phase = InitPhase::Ready;
                self.scan_mode = if self.pairing_enabled {
                    ScanMode::Pairing
                } else {
                    ScanMode::FastWake
                };
                self.fast_page_scan_params = true;
                if let Some(local_addr) = self.local_addr {
                    self.events.push_back(DirectHciEvent::AdapterReady { local_addr });
                }
                self.start_inquiry_if_needed(transport)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_inquiry_result(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
        with_rssi: bool,
    ) -> Result<(), String> {
        if !self.pairing_enabled || params.is_empty() {
            return Ok(());
        }
        let count = params[0] as usize;
        if count == 0 || params.len() < 1 + count * 14 {
            return Ok(());
        }
        // Bluetooth Core Spec Vol 4, Part E, 7.7.2 & 7.7.33:
        // Both EVT_INQUIRY_RESULT (0x02) and EVT_INQUIRY_RESULT_WITH_RSSI (0x22)
        // use Struct-of-Arrays layout across `count` responses!
        //   0x02: BD_ADDR[6*N], PSRM[N], Reserved[2*N], CoD[3*N], ClockOffset[2*N]
        //   0x22: BD_ADDR[6*N], PSRM[N], Reserved[1*N], CoD[3*N], ClockOffset[2*N], RSSI[N]
        let bd_base = 1;
        let psrm_base = bd_base + 6 * count;
        let cod_base = psrm_base + count + if with_rssi { count } else { 2 * count };
        let clk_base = cod_base + 3 * count;

        for i in 0..count {
            let mut le = [0u8; 6];
            le.copy_from_slice(&params[bd_base + i * 6..bd_base + (i + 1) * 6]);
            let addr = BdAddr::from_le_bytes(le);
            let psrm = params[psrm_base + i];
            let cod = u32::from_le_bytes([
                params[cod_base + i * 3],
                params[cod_base + i * 3 + 1],
                params[cod_base + i * 3 + 2],
                0,
            ]);
            let clock_offset =
                u16::from_le_bytes([params[clk_base + i * 2], params[clk_base + i * 2 + 1]]);
            self.maybe_pair_candidate(transport, addr, cod, psrm, clock_offset)?;
        }
        Ok(())
    }

    fn handle_extended_inquiry_result(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if !self.pairing_enabled || params.len() < 15 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[1..7]);
        let addr = BdAddr::from_le_bytes(le);
        let psrm = params[7];
        let cod = u32::from_le_bytes([params[9], params[10], params[11], 0]);
        let clock_offset = u16::from_le_bytes([params[12], params[13]]);
        self.maybe_pair_candidate(transport, addr, cod, psrm, clock_offset)
    }

    fn maybe_pair_candidate(
        &mut self,
        transport: &mut dyn HciTransport,
        addr: BdAddr,
        cod: u32,
        page_scan_rep_mode: u8,
        clock_offset: u16,
    ) -> Result<(), String> {
        if !is_gamepad_cod(cod) {
            return Ok(());
        }
        if !self.connecting_addrs.is_empty()
            || self.connections.values().any(|c| c.addr == addr)
        {
            return Ok(());
        }
        self.events.push_back(DirectHciEvent::Log(format!(
            "Found gamepad {addr} (COD=0x{cod:06X}); initiating pairing connection..."
        )));
        self.stop_inquiry_if_active(transport)?;
        self.connecting_addrs.insert(addr);
        // HCI_Create_Connection (0x0405):
        // bd_addr(6), packet_type(2)=0xCC18, psrm(1), reserved(1)=0,
        // clock_offset(2), allow_role_switch(1)=0x00 (do not switch role)
        let mut p = [0u8; 13];
        p[0..6].copy_from_slice(&addr.to_le_bytes());
        p[6..8].copy_from_slice(&0xCC18u16.to_le_bytes());
        p[8] = page_scan_rep_mode;
        p[9] = 0x00;
        p[10..12].copy_from_slice(&(clock_offset | 0x8000).to_le_bytes());
        p[12] = 0x00;
        transport.send_cmd(OPCODE_CREATE_CONNECTION, &p)?;
        Ok(())
    }

    fn handle_connection_request(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 10 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[0..6]);
        let addr = BdAddr::from_le_bytes(le);
        let cod = u32::from_le_bytes([params[6], params[7], params[8], 0]);
        let link_type = params[9];

        let allowed = link_type == 0x01
            && (self.store.contains(addr) || (self.pairing_enabled && is_gamepad_cod(cod)));
        if !allowed {
            let mut reject = [0u8; 7];
            reject[0..6].copy_from_slice(&addr.to_le_bytes());
            reject[6] = 0x0F; // Connection Rejected due to Unacceptable BD_ADDR
            transport.send_cmd(OPCODE_REJECT_CONNECTION_REQUEST, &reject)?;
            return Ok(());
        }

        self.pending_wake_start.insert(addr, Instant::now());
        self.stop_inquiry_if_active(transport)?;
        // CRITICAL: role = 0x01 (Remain Slave — do NOT force Role Switch on RTL8851BE!).
        let mut accept = [0u8; 7];
        accept[0..6].copy_from_slice(&addr.to_le_bytes());
        accept[6] = 0x01;
        transport.send_cmd(OPCODE_ACCEPT_CONNECTION_REQUEST, &accept)?;
        Ok(())
    }

    fn handle_connection_complete(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 11 {
            return Ok(());
        }
        let status = params[0];
        let handle = u16::from_le_bytes([params[1], params[2]]) & 0x0FFF;
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[3..9]);
        let addr = BdAddr::from_le_bytes(le);
        let outgoing = self.connecting_addrs.remove(&addr);
        let wake_started = self.pending_wake_start.remove(&addr);

        if status != 0 {
            self.events.push_back(DirectHciEvent::Log(format!(
                "HCI Connection Complete failed for {addr}: status=0x{status:02X}"
            )));
            self.start_inquiry_if_needed(transport)?;
            return Ok(());
        }

        // Evict any zombie handle for the same controller address if the
        // controller reconnected before EVT_DISCONNECTION_COMPLETE arrived,
        // so player LEDs and connection state stay accurate.
        self.connections.retain(|h, c| *h == handle || c.addr != addr);

        let known_kind = self.store.get(addr).and_then(|s| s.kind);
        let player_led = self.compute_player_led(
            handle,
            known_kind.unwrap_or(ControllerKind::JoyConLeft),
        );
        let conn = Connection::new(handle, addr, outgoing, known_kind, wake_started, player_led);
        self.connections.insert(handle, conn);

        // Enforce Link Policy 0x0000 (no Sniff, no Role Switch) on this handle too.
        let mut lp = [0u8; 4];
        lp[0..2].copy_from_slice(&handle.to_le_bytes());
        lp[2..4].copy_from_slice(&0x0000u16.to_le_bytes());
        transport.send_cmd(OPCODE_WRITE_LINK_POLICY_SETTINGS, &lp)?;

        // Bound outbound ACL retries (e.g. rumble) to 100 ms (160 * 0.625 ms)
        // so a stale packet during a brief RF fade expires instead of wedging TX.
        let mut flush = [0u8; 4];
        flush[0..2].copy_from_slice(&handle.to_le_bytes());
        flush[2..4].copy_from_slice(&0x00A0u16.to_le_bytes());
        transport.send_cmd(OPCODE_WRITE_AUTOMATIC_FLUSH_TIMEOUT, &flush)?;

        if outgoing {
            // Set a 5.0 s (8000 * 0.625 ms) Link Supervision Timeout while the
            // host is master so a dropped link emits Disconnection Complete
            // cleanly instead of lingering as a zombie handle.
            let mut lst = [0u8; 4];
            lst[0..2].copy_from_slice(&handle.to_le_bytes());
            lst[2..4].copy_from_slice(&0x1F40u16.to_le_bytes());
            transport.send_cmd(OPCODE_WRITE_LINK_SUPERVISION_TIMEOUT, &lst)?;
            // Trigger SSP Just Works authentication & link key generation.
            transport.send_cmd(OPCODE_AUTHENTICATION_REQUESTED, &handle.to_le_bytes())?;
        }

        // Replay any ACL packets that arrived on Bulk IN before this
        // `EVT_CONNECTION_COMPLETE` arrived on Interrupt IN.
        if let Some(queued) = self.early_acl.remove(&handle) {
            self.events.push_back(DirectHciEvent::Log(format!(
                "Replayed {} early ACL packet(s) for {addr} (handle 0x{handle:04X}).",
                queued.len()
            )));
            for pkt in queued {
                self.handle_acl(transport, &pkt)?;
            }
        }
        Ok(())
    }

    fn handle_disconnection_complete(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 4 {
            return Ok(());
        }
        let handle = u16::from_le_bytes([params[1], params[2]]) & 0x0FFF;
        let reason = params[3];
        self.early_acl.remove(&handle);
        if let Some(conn) = self.connections.remove(&handle) {
            if !conn.hid_ready {
                self.events.push_back(DirectHciEvent::Log(format!(
                    "Controller {} disconnected before HID ready (reason 0x{reason:02X}, enc={}, ctrl={:04X}/{:04X}:{}/{}, intr={:04X}/{:04X}:{}/{}).",
                    conn.addr,
                    conn.encrypted,
                    conn.control.local_cid,
                    conn.control.remote_cid,
                    conn.control.local_conf_done,
                    conn.control.remote_conf_done,
                    conn.interrupt.local_cid,
                    conn.interrupt.remote_cid,
                    conn.interrupt.local_conf_done,
                    conn.interrupt.remote_conf_done,
                )));
            }
            self.events.push_back(DirectHciEvent::ControllerDisconnected {
                addr: conn.addr,
                reason,
            });
        }
        self.update_scan_mode(transport)?;
        self.start_inquiry_if_needed(transport)?;
        Ok(())
    }

    fn handle_link_key_request(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 6 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[0..6]);
        let addr = BdAddr::from_le_bytes(le);

        let outgoing = self.connecting_addrs.contains(&addr)
            || self
                .connections
                .values()
                .any(|c| c.addr == addr && c.outgoing);
        let retrying_pair =
            self.pairing_enabled && outgoing && self.rejected_pairing_keys.contains(&addr);
        if !retrying_pair
            && let Some(stored) = self.store.get(addr)
        {
            let mut reply = [0u8; 22];
            reply[0..6].copy_from_slice(&addr.to_le_bytes());
            reply[6..22].copy_from_slice(&stored.link_key.0);
            transport.send_cmd(OPCODE_LINK_KEY_REQUEST_REPLY, &reply)?;
        } else {
            transport.send_cmd(OPCODE_LINK_KEY_REQUEST_NEG_REPLY, &addr.to_le_bytes())?;
        }
        Ok(())
    }

    fn handle_link_key_notification(&mut self, params: &[u8]) -> Result<(), String> {
        if params.len() < 23 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[0..6]);
        let addr = BdAddr::from_le_bytes(le);
        let mut key = [0u8; 16];
        key.copy_from_slice(&params[6..22]);
        let key_type = params[22];

        let kind = self
            .connections
            .values()
            .find(|c| c.addr == addr && c.kind_confirmed)
            .map(|c| c.kind);
        self.store.upsert(addr, LinkKey(key), key_type, kind)?;
        self.rejected_pairing_keys.remove(&addr);
        self.events
            .push_back(DirectHciEvent::PairingStored { addr, kind });
        Ok(())
    }

    fn handle_io_cap_request(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 6 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[0..6]);
        let addr = BdAddr::from_le_bytes(le);
        // Just Works + General Bonding:
        // IO Capability = 0x03 (NoInputNoOutput), OOB = 0x00, AuthReq = 0x04 (General Bonding, no MITM)
        let mut reply = [0u8; 9];
        reply[0..6].copy_from_slice(&addr.to_le_bytes());
        reply[6] = 0x03;
        reply[7] = 0x00;
        reply[8] = 0x04;
        transport.send_cmd(OPCODE_IO_CAPABILITY_REQUEST_REPLY, &reply)
    }

    fn handle_user_confirm_request(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 6 {
            return Ok(());
        }
        let mut le = [0u8; 6];
        le.copy_from_slice(&params[0..6]);
        let addr = BdAddr::from_le_bytes(le);
        transport.send_cmd(OPCODE_USER_CONFIRMATION_REQUEST_REPLY, &addr.to_le_bytes())
    }

    fn handle_auth_complete(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 3 {
            return Ok(());
        }
        let status = params[0];
        let handle = u16::from_le_bytes([params[1], params[2]]) & 0x0FFF;
        if status != 0 {
            self.events.push_back(DirectHciEvent::Log(format!(
                "HCI Authentication failed on handle 0x{handle:04X}: status=0x{status:02X}"
            )));
            const PIN_OR_KEY_MISSING: u8 = 0x06;
            if status == PIN_OR_KEY_MISSING
                && self.pairing_enabled
                && let Some(conn) = self.connections.get(&handle)
                && conn.outgoing
                && self.store.contains(conn.addr)
                && self.rejected_pairing_keys.insert(conn.addr)
            {
                self.events.push_back(DirectHciEvent::Log(format!(
                    "Saved key rejected by {}; retrying pairing with a fresh key.",
                    conn.addr
                )));
                let mut disconnect = [0u8; 3];
                disconnect[..2].copy_from_slice(&handle.to_le_bytes());
                disconnect[2] = 0x13; // Remote User Terminated Connection
                transport.send_cmd(OPCODE_DISCONNECT, &disconnect)?;
            }
            return Ok(());
        }
        if self.connections.get(&handle).is_some_and(|c| c.outgoing) {
            let mut p = [0u8; 3];
            p[0..2].copy_from_slice(&handle.to_le_bytes());
            p[2] = 0x01; // Encryption ON
            transport.send_cmd(OPCODE_SET_CONNECTION_ENCRYPTION, &p)?;
        }
        Ok(())
    }

    fn handle_num_completed_packets(&mut self, params: &[u8]) {
        if params.is_empty() {
            return;
        }
        let count = params[0] as usize;
        if params.len() < 1 + count * 4 {
            return;
        }
        for i in 0..count {
            let off = 1 + i * 2;
            let handle = u16::from_le_bytes([params[off], params[off + 1]]) & 0x0FFF;
            let num_off = 1 + count * 2 + i * 2;
            let completed = u16::from_le_bytes([params[num_off], params[num_off + 1]]);
            if let Some(conn) = self.connections.get_mut(&handle) {
                conn.in_flight_acl = conn.in_flight_acl.saturating_sub(completed);
            }
        }
    }

    fn handle_encryption_change(
        &mut self,
        transport: &mut dyn HciTransport,
        params: &[u8],
    ) -> Result<(), String> {
        if params.len() < 4 {
            return Ok(());
        }
        let status = params[0];
        let handle = u16::from_le_bytes([params[1], params[2]]) & 0x0FFF;
        let enabled = params[3] != 0;
        if status != 0 || !enabled {
            return Ok(());
        }
        let should_open_control = if let Some(conn) = self.connections.get_mut(&handle) {
            let first = !conn.encrypted;
            conn.encrypted = true;
            first && conn.outgoing && conn.control.local_cid == 0
        } else {
            false
        };
        if should_open_control {
            let scid = self.alloc_cid();
            let ident = self.alloc_ident();
            if let Some(conn) = self.connections.get_mut(&handle) {
                conn.control.local_cid = scid;
            }
            let frame = l2cap::build_conn_req(ident, PSM_HID_CONTROL, scid);
            transport.send_acl(handle, 0x00, &frame)?;
        }
        Ok(())
    }

    fn handle_acl(&mut self, transport: &mut dyn HciTransport, acl: &[u8]) -> Result<(), String> {
        if acl.len() < 4 {
            return Ok(());
        }
        let hdr = u16::from_le_bytes([acl[0], acl[1]]);
        let handle = hdr & 0x0FFF;
        let pb_flag = ((hdr >> 12) & 0x03) as u8;
        let data_len = u16::from_le_bytes([acl[2], acl[3]]) as usize;
        if acl.len() < 4 + data_len {
            return Ok(());
        }
        let payload = &acl[4..4 + data_len];

        let pdu = {
            let Some(conn) = self.connections.get_mut(&handle) else {
                // USB Bulk IN (ACL) can occasionally beat USB Interrupt IN
                // (`EVT_CONNECTION_COMPLETE`) by ~1 ms when two Joy-Cons wake
                // simultaneously. Buffer briefly and replay on Connection Complete.
                let queue = self.early_acl.entry(handle).or_default();
                if queue.len() < 16 {
                    queue.push(acl.to_vec());
                }
                return Ok(());
            };
            conn.reassembler.push(pb_flag, payload)
        };
        let Some((cid, pdu_bytes)) = pdu else {
            return Ok(());
        };

        if cid == CID_SIGNALING {
            self.handle_l2cap_signaling(transport, handle, &pdu_bytes)?;
        } else {
            self.handle_l2cap_data(handle, cid, &pdu_bytes)?;
        }
        Ok(())
    }

    fn handle_l2cap_signaling(
        &mut self,
        transport: &mut dyn HciTransport,
        handle: u16,
        sig: &[u8],
    ) -> Result<(), String> {
        let mut off = 0;
        while off + 4 <= sig.len() {
            let code = sig[off];
            let ident = sig[off + 1];
            let len = u16::from_le_bytes([sig[off + 2], sig[off + 3]]) as usize;
            if off + 4 + len > sig.len() {
                break;
            }
            let p = &sig[off + 4..off + 4 + len];
            off += 4 + len;

            match code {
                SIG_INFO_REQ if p.len() >= 2 => {
                    let info_type = u16::from_le_bytes([p[0], p[1]]);
                    let rsp = l2cap::build_info_rsp_not_supported(ident, info_type);
                    transport.send_acl(handle, 0x00, &rsp)?;
                }
                SIG_CONN_REQ if p.len() >= 4 => {
                    let psm = u16::from_le_bytes([p[0], p[1]]);
                    let scid = u16::from_le_bytes([p[2], p[3]]);
                    if psm == PSM_HID_CONTROL || psm == PSM_HID_INTERRUPT {
                        let dcid = self.alloc_cid();
                        let conf_ident = self.alloc_ident();
                        if let Some(conn) = self.connections.get_mut(&handle) {
                            let ch = if psm == PSM_HID_CONTROL {
                                &mut conn.control
                            } else {
                                &mut conn.interrupt
                            };
                            ch.local_cid = dcid;
                            ch.remote_cid = scid;
                            ch.local_conf_done = false;
                            ch.remote_conf_done = false;
                        }
                        let rsp = l2cap::build_conn_rsp(ident, dcid, scid, 0x0000, 0x0000);
                        transport.send_acl(handle, 0x00, &rsp)?;
                        let conf = l2cap::build_conf_req(conf_ident, scid, DEFAULT_LOCAL_MTU);
                        transport.send_acl(handle, 0x00, &conf)?;
                    } else {
                        // Refuse unsupported PSM (e.g. SDP) cleanly with PSM Not Supported (0x0002).
                        let rsp = l2cap::build_conn_rsp(ident, 0, scid, 0x0002, 0x0000);
                        transport.send_acl(handle, 0x00, &rsp)?;
                    }
                }
                SIG_CONN_RSP if p.len() >= 8 => {
                    let dcid = u16::from_le_bytes([p[0], p[1]]);
                    let scid = u16::from_le_bytes([p[2], p[3]]);
                    let result = u16::from_le_bytes([p[4], p[5]]);
                    if result == 0x0000 {
                        let conf_ident = self.alloc_ident();
                        if let Some(conn) = self.connections.get_mut(&handle) {
                            if conn.control.local_cid == scid {
                                conn.control.remote_cid = dcid;
                            } else if conn.interrupt.local_cid == scid {
                                conn.interrupt.remote_cid = dcid;
                            }
                        }
                        let conf = l2cap::build_conf_req(conf_ident, dcid, DEFAULT_LOCAL_MTU);
                        transport.send_acl(handle, 0x00, &conf)?;
                    }
                }
                SIG_CONF_REQ if p.len() >= 4 => {
                    let dcid = u16::from_le_bytes([p[0], p[1]]);
                    let mtu = l2cap::parse_conf_mtu(&p[4..]);
                    let remote_cid = if let Some(conn) = self.connections.get_mut(&handle) {
                        if conn.control.local_cid == dcid {
                            conn.control.remote_conf_done = true;
                            Some(conn.control.remote_cid)
                        } else if conn.interrupt.local_cid == dcid {
                            conn.interrupt.remote_conf_done = true;
                            Some(conn.interrupt.remote_cid)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(rcid) = remote_cid {
                        let rsp = l2cap::build_conf_rsp(ident, rcid, mtu);
                        transport.send_acl(handle, 0x00, &rsp)?;
                        self.check_hid_channels_ready(transport, handle)?;
                    }
                }
                SIG_CONF_RSP if p.len() >= 6 => {
                    let scid = u16::from_le_bytes([p[0], p[1]]);
                    let result = u16::from_le_bytes([p[4], p[5]]);
                    if result == 0x0000 {
                        if let Some(conn) = self.connections.get_mut(&handle) {
                            if conn.control.local_cid == scid {
                                conn.control.local_conf_done = true;
                            } else if conn.interrupt.local_cid == scid {
                                conn.interrupt.local_conf_done = true;
                            }
                        }
                        self.check_hid_channels_ready(transport, handle)?;
                    }
                }
                SIG_DISCONN_REQ if p.len() >= 4 => {
                    let dcid = u16::from_le_bytes([p[0], p[1]]);
                    let scid = u16::from_le_bytes([p[2], p[3]]);
                    let rsp = l2cap::build_disconn_rsp(ident, dcid, scid);
                    transport.send_acl(handle, 0x00, &rsp)?;
                    if let Some(conn) = self.connections.get_mut(&handle) {
                        if conn.control.local_cid == dcid {
                            conn.control = L2capChannel::default();
                        } else if conn.interrupt.local_cid == dcid {
                            conn.interrupt = L2capChannel::default();
                        }
                    }
                }
                SIG_DISCONN_RSP => {}
                _ => {}
            }
        }
        Ok(())
    }

    fn check_hid_channels_ready(
        &mut self,
        transport: &mut dyn HciTransport,
        handle: u16,
    ) -> Result<(), String> {
        if let Some(conn) = self.connections.get_mut(&handle)
            && conn.control.is_open()
            && conn.ctrl_opened_at.is_none()
        {
            conn.ctrl_opened_at = Some(Instant::now());
        }

        // For outgoing pairing connections, once HID-Control is open, open HID-Interrupt.
        let need_outgoing_interrupt = self.connections.get(&handle).is_some_and(|c| {
            c.outgoing && c.control.is_open() && c.interrupt.local_cid == 0
        });
        if need_outgoing_interrupt {
            let scid = self.alloc_cid();
            let ident = self.alloc_ident();
            if let Some(conn) = self.connections.get_mut(&handle) {
                conn.interrupt.local_cid = scid;
            }
            let frame = l2cap::build_conn_req(ident, PSM_HID_INTERRUPT, scid);
            transport.send_acl(handle, 0x00, &frame)?;
            return Ok(());
        }

        // For both incoming and outgoing connections, once BOTH Control & Interrupt
        // are open, mark HID ready and enqueue the Joy-Con 49-byte setup sequence.
        let became_ready = if let Some(conn) = self.connections.get_mut(&handle) {
            if !conn.hid_ready && conn.control.is_open() && conn.interrupt.is_open() {
                conn.hid_ready = true;
                conn.enqueue_joycon_setup();
                let reconnect_ms = conn
                    .wake_started
                    .take()
                    .map(|t| t.elapsed().as_millis().min(u32::MAX as u128) as u32);
                Some((conn.addr, conn.kind, reconnect_ms))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((addr, kind, reconnect_ms)) = became_ready {
            self.events.push_back(DirectHciEvent::ControllerConnected {
                addr,
                kind,
                reconnect_ms,
            });
            self.update_scan_mode(transport)?;
            self.start_inquiry_if_needed(transport)?;
        }
        Ok(())
    }

    /// Send a raw 8-byte Joy-Con HD Rumble payload (`OUTPUT 0x10`) over the
    /// open L2CAP HID-Interrupt channel.
    ///
    /// Returns `Ok(true)` if sent (or controller not connected), or `Ok(false)`
    /// if the adapter's ACL TX buffer is currently busy and the caller should
    /// defer rumble until `EVT_NUMBER_OF_COMPLETED_PACKETS` frees a slot.
    pub fn send_rumble(
        &mut self,
        transport: &mut dyn HciTransport,
        addr: BdAddr,
        rumble: [u8; 8],
    ) -> Result<bool, String> {
        const MAX_INFLIGHT_RUMBLE_PER_CONN: u16 = 2;
        const MAX_TOTAL_INFLIGHT_ACL: u16 = 6;
        const INFLIGHT_STALE_TIMEOUT: Duration = Duration::from_millis(500);

        let now = Instant::now();
        for conn in self.connections.values_mut() {
            if conn.in_flight_acl > 0
                && conn
                    .last_acl_tx_at
                    .is_some_and(|at| now.duration_since(at) >= INFLIGHT_STALE_TIMEOUT)
            {
                conn.in_flight_acl = 0;
            }
        }
        let total_inflight: u16 = self.connections.values().map(|c| c.in_flight_acl).sum();
        let Some(conn) = self
            .connections
            .values_mut()
            .find(|c| c.addr == addr && c.hid_ready && c.interrupt.remote_cid != 0)
        else {
            return Ok(true);
        };
        if conn.in_flight_acl >= MAX_INFLIGHT_RUMBLE_PER_CONN
            || total_inflight >= MAX_TOTAL_INFLIGHT_ACL
        {
            return Ok(false);
        }
        let pkt_num = conn.packet_num;
        conn.packet_num = (conn.packet_num + 1) & 0x0F;
        let payload = l2cap::build_joycon_rumble(pkt_num, rumble);
        let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
        transport.send_acl(conn.handle, 0x00, &frame)?;
        conn.in_flight_acl = conn.in_flight_acl.saturating_add(1);
        conn.last_acl_tx_at = Some(now);
        Ok(true)
    }

    /// Forward a raw HID Interrupt OUTPUT report (without the `0xA2` Bluetooth
    /// HID transaction header) straight to the Joy-Con over L2CAP `PSM 0x0013`.
    /// Used on Linux `/dev/uhid` so `hid-nintendo`, Steam Input, and SDL can
    /// send raw SPI reads, LEDs, and native Nintendo HD Rumble waveforms.
    pub fn send_raw_hid_output(
        &mut self,
        transport: &mut dyn HciTransport,
        addr: BdAddr,
        report: &[u8],
    ) -> Result<(), String> {
        if report.is_empty() {
            return Ok(());
        }
        let Some(conn) = self
            .connections
            .values_mut()
            .find(|c| c.addr == addr && c.hid_ready && c.interrupt.remote_cid != 0)
        else {
            return Ok(());
        };
        let mut payload = Vec::with_capacity(1 + report.len());
        payload.push(0xA2); // Bluetooth HID DATA | OUTPUT
        payload.extend_from_slice(report);
        // Keep JoyPair's packet counter loosely synced with external senders.
        if matches!(report[0], 0x01 | 0x10) && report.len() >= 2 {
            conn.packet_num = (report[1].wrapping_add(1)) & 0x0F;
        }
        let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
        transport.send_acl(conn.handle, 0x00, &frame)
    }

    fn flush_setup_queues(&mut self, transport: &mut dyn HciTransport) -> Result<(), String> {
        let now = Instant::now();

        // Recovery for incoming Joy-Con wakes where HID-Control (0x0011) opens
        // cleanly during a dual-controller simultaneous wake, but the Joy-Con's
        // Broadcom firmware fails to initiate HID-Interrupt (0x0013) within
        // 500 ms (normal incoming delay is 60-90 ms). Without intervention, the
        // Joy-Con sits idle for 10 seconds until its own L2CAP RTX timeout drops
        // the link and re-pages. Proactively disconnecting at 500 ms lets the
        // Joy-Con re-page immediately (~0.9 s total instead of ~10.5 s).
        let stalled_handles: Vec<(u16, BdAddr)> = self
            .connections
            .values()
            .filter(|c| {
                !c.hid_ready
                    && !c.outgoing
                    && !c.stall_disconnect_sent
                    && c.control.is_open()
                    && c.interrupt.local_cid == 0
                    && c.ctrl_opened_at
                        .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(500))
            })
            .map(|c| (c.handle, c.addr))
            .collect();
        for (handle, addr) in stalled_handles {
            if let Some(conn) = self.connections.get_mut(&handle) {
                conn.stall_disconnect_sent = true;
            }
            self.events.push_back(DirectHciEvent::Log(format!(
                "HID-Interrupt stalled >500 ms for {addr} (h=0x{handle:04X}); disconnecting so it re-pages immediately."
            )));
            let mut p = [0u8; 3];
            p[0..2].copy_from_slice(&handle.to_le_bytes());
            p[2] = 0x13; // Remote User Terminated Connection
            transport.send_cmd(OPCODE_DISCONNECT, &p)?;
        }

        let retry_timeout = Duration::from_millis(350);
        let inter_cmd_gap = Duration::from_millis(25);
        const MAX_ATTEMPTS: u8 = 4;

        for conn in self.connections.values_mut() {
            if !conn.hid_ready || conn.interrupt.remote_cid == 0 {
                continue;
            }
            if let Some((subcmd, args, sent_at, attempts)) = conn.inflight_subcmd.as_mut() {
                if now.duration_since(*sent_at) < retry_timeout {
                    continue;
                }
                // Calibration is optional. Give each read one attempt so a
                // controller that does not support it can finish setup promptly.
                if *subcmd != SPI_READ && *attempts < MAX_ATTEMPTS {
                    let pkt_num = conn.packet_num;
                    conn.packet_num = (conn.packet_num + 1) & 0x0F;
                    let payload = l2cap::build_joycon_subcommand(pkt_num, *subcmd, args);
                    let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
                    transport.send_acl(conn.handle, 0x00, &frame)?;
                    *sent_at = now;
                    *attempts += 1;
                    continue;
                } else {
                    self.events.push_back(DirectHciEvent::Log(format!(
                        "Setup subcommand 0x{:02X} timed out for {} ({})",
                        *subcmd,
                        conn.kind.label(),
                        conn.addr
                    )));
                    conn.inflight_subcmd = None;
                }
            }

            if conn.inflight_subcmd.is_none() && !conn.setup_queue.is_empty() {
                if conn
                    .last_ack_at
                    .is_some_and(|ack_at| now.duration_since(ack_at) < inter_cmd_gap)
                {
                    continue;
                }
                if let Some((subcmd, args)) = conn.setup_queue.pop_front() {
                    let pkt_num = conn.packet_num;
                    conn.packet_num = (conn.packet_num + 1) & 0x0F;
                    let payload = l2cap::build_joycon_subcommand(pkt_num, subcmd, &args);
                    let frame = l2cap::wrap_l2cap(conn.interrupt.remote_cid, &payload);
                    transport.send_acl(conn.handle, 0x00, &frame)?;
                    conn.inflight_subcmd = Some((subcmd, args, now, 1));
                }
            }
        }

        // Once all active controllers have completed their setup queue, resume
        // Periodic Inquiry if the pairing window is still open.
        if self.pairing_enabled && !self.inquiry_active {
            self.start_inquiry_if_needed(transport)?;
        }
        Ok(())
    }

    fn handle_l2cap_data(&mut self, handle: u16, cid: u16, data: &[u8]) -> Result<(), String> {
        let Some(conn) = self.connections.get_mut(&handle) else {
            return Ok(());
        };
        if cid != conn.interrupt.local_cid {
            return Ok(());
        }
        let raw_report = if data.first() == Some(&0xA1) {
            &data[1..]
        } else {
            data
        };
        let conn_addr = conn.addr;
        let conn_kind = conn.kind;
        let forward_raw = conn.kind_confirmed && !conn.has_pending_setup() && !raw_report.is_empty();

        let parsed = l2cap::parse_joycon_hid_packet(conn_kind, data);
        match parsed {
            Some(JoyConHidPacket::SubcmdReply { ack, subcmd, data }) => {
                let was_ours =
                    conn.inflight_subcmd
                        .as_ref()
                        .is_some_and(|(inflight_id, args, ..)| {
                            *inflight_id == subcmd
                                && (subcmd != SPI_READ || data.starts_with(args) || ack & 0x80 == 0)
                        });
                if was_ours {
                    conn.inflight_subcmd = None;
                    conn.last_ack_at = Some(Instant::now());
                }
                if was_ours && subcmd == SPI_READ && ack == 0x90 {
                    conn.apply_spi_calibration_reply(&data);
                } else if subcmd == 0x02
                    && let Some(detected) = l2cap::kind_from_device_info_reply(&data)
                {
                    let addr = conn.addr;
                    let first_confirm = !conn.kind_confirmed || conn.kind != detected;
                    conn.kind = detected;
                    conn.kind_confirmed = true;
                    let _ = self.store.set_kind(addr, detected);
                    if first_confirm {
                        let new_led = self.compute_player_led(handle, detected);
                        if let Some(conn) = self.connections.get_mut(&handle) {
                            conn.player_led = new_led;
                            for (queued_id, queued_args) in &mut conn.setup_queue {
                                if *queued_id == 0x30 {
                                    *queued_args = vec![new_led];
                                }
                            }
                        }
                        self.events.push_back(DirectHciEvent::ControllerIdentified {
                            addr,
                            kind: detected,
                        });
                        self.events.push_back(DirectHciEvent::Log(format!(
                            "Identified {} at {addr} (ack=0x{ack:02X})",
                            detected.label()
                        )));
                    }
                } else if was_ours && subcmd == 0x30 {
                    self.events.push_back(DirectHciEvent::Log(format!(
                        "Player LED set (0x{:02X}, ack=0x{ack:02X}) for {} ({})",
                        conn.player_led,
                        conn.kind.label(),
                        conn.addr
                    )));
                } else if was_ours && subcmd == 0x08 {
                    self.events.push_back(DirectHciEvent::Log(format!(
                        "Setup complete (Fast Connect enabled, ack=0x{ack:02X}) for {} ({})",
                        conn.kind.label(),
                        conn.addr
                    )));
                    self.events
                        .push_back(DirectHciEvent::SetupComplete { addr: conn.addr });
                }
            }
            Some(JoyConHidPacket::StandardInput(mut report)) => {
                if conn_kind != ControllerKind::JoyConRight
                    && let Some(calibration) = conn.left_calibration
                {
                    report.left_stick = calibration.apply(report.left_stick);
                }
                if conn_kind != ControllerKind::JoyConLeft
                    && let Some(calibration) = conn.right_calibration
                {
                    report.right_stick = calibration.apply(report.right_stick);
                }
                if let (Some(imu), Some(calibration)) = (report.imu.as_mut(), conn.imu_calibration) {
                    imu.calibration = Some(calibration);
                }
                self.events.push_back(DirectHciEvent::InputReport {
                    addr: conn_addr,
                    kind: conn_kind,
                    report,
                });
            }
            None => {}
        }

        if forward_raw {
            let final_kind = self
                .connections
                .get(&handle)
                .map(|c| c.kind)
                .unwrap_or(conn_kind);
            self.events.push_back(DirectHciEvent::RawHidReport {
                addr: conn_addr,
                kind: final_kind,
                report: raw_report.to_vec(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MockTransport {
        sent_cmds: Vec<(u16, Vec<u8>)>,
        sent_acls: Vec<(u16, u8, Vec<u8>)>,
        inbound: VecDeque<HciInbound>,
    }

    impl MockTransport {
        fn push_cmd_complete(&mut self, opcode: u16, extra: &[u8]) {
            let mut evt = vec![EVT_COMMAND_COMPLETE, (4 + extra.len()) as u8, 1];
            evt.extend_from_slice(&opcode.to_le_bytes());
            evt.push(0x00); // status = success
            evt.extend_from_slice(extra);
            self.inbound.push_back(HciInbound::Event(evt));
        }

        fn push_acl_l2cap(&mut self, handle: u16, l2cap_frame: Vec<u8>) {
            let mut acl = Vec::with_capacity(4 + l2cap_frame.len());
            let hdr = (handle & 0x0FFF) | (0x02 << 12);
            acl.extend_from_slice(&hdr.to_le_bytes());
            acl.extend_from_slice(&(l2cap_frame.len() as u16).to_le_bytes());
            acl.extend_from_slice(&l2cap_frame);
            self.inbound.push_back(HciInbound::Acl(acl));
        }
    }

    impl HciTransport for MockTransport {
        fn send_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<(), String> {
            self.sent_cmds.push((opcode, params.to_vec()));
            Ok(())
        }
        fn send_acl(&mut self, handle: u16, pb_flag: u8, payload: &[u8]) -> Result<(), String> {
            self.sent_acls.push((handle, pb_flag, payload.to_vec()));
            Ok(())
        }
        fn poll_packet(&mut self, _timeout_ms: u32) -> Result<Option<HciInbound>, String> {
            Ok(self.inbound.pop_front())
        }
    }

    #[test]
    fn stick_calibration_reaches_full_range_and_prefers_valid_user_data() {
        fn pack(x: u16, y: u16) -> [u8; 3] {
            [x as u8, ((x >> 8) | (y << 4)) as u8, (y >> 4) as u8]
        }

        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        let addr = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let mut conn =
            Connection::new(1, addr, false, Some(ControllerKind::ProController), None, 1);
        conn.interrupt.local_cid = 0x41;
        conn.inflight_subcmd = Some((SPI_READ, FACTORY_STICKS.to_vec(), Instant::now(), 1));
        host.connections.insert(1, conn);

        let mut factory = vec![0; 15];
        factory[0] = 0x21;
        factory[13] = 0x90;
        factory[14] = SPI_READ;
        factory.extend_from_slice(&FACTORY_STICKS);
        for pair in [
            (1200, 1000),
            (2100, 1900),
            (1100, 1000),
            (1900, 2100),
            (1000, 1200),
            (1300, 1100),
        ] {
            factory.extend_from_slice(&pack(pair.0, pair.1));
        }
        host.handle_l2cap_data(1, 0x41, &factory).unwrap();

        host.connections.get_mut(&1).unwrap().inflight_subcmd =
            Some((SPI_READ, USER_STICKS.to_vec(), Instant::now(), 1));
        host.handle_l2cap_data(1, 0x41, &factory).unwrap();
        assert!(host.connections[&1].inflight_subcmd.is_some());

        let mut user = factory[..15].to_vec();
        user.extend_from_slice(&USER_STICKS);
        user.extend_from_slice(&[0xB2, 0xA1]);
        for pair in [(950, 1000), (2050, 2000), (900, 1000)] {
            user.extend_from_slice(&pack(pair.0, pair.1));
        }
        user.extend_from_slice(&[0xFF; 11]);
        host.handle_l2cap_data(1, 0x41, &user).unwrap();

        let mut input = [0; 49];
        input[0] = 0x30;
        input[6..9].copy_from_slice(&pack(3000, 2000));
        input[9..12].copy_from_slice(&pack(1900, 900));
        host.handle_l2cap_data(1, 0x41, &input).unwrap();
        let report = host
            .events
            .iter()
            .find_map(|event| match event {
                DirectHciEvent::InputReport { report, .. } => Some(report),
                _ => None,
            })
            .unwrap();
        assert_eq!((report.left_stick.x, report.left_stick.y), (1.0, 0.0));
        assert_eq!((report.right_stick.x, report.right_stick.y), (0.0, -1.0));
        assert_eq!(
            (report.left_stick.raw_x, report.right_stick.raw_y),
            (3000, 900)
        );
    }

    #[test]
    fn init_sets_slave_safe_link_policy_and_valid_interlaced_page_scan() {
        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        host.start(&mut t).unwrap();

        let local = BdAddr::parse("02:11:22:33:44:55").unwrap();
        t.push_cmd_complete(OPCODE_RESET, &[]);
        t.push_cmd_complete(OPCODE_SET_EVENT_MASK, &[]);
        t.push_cmd_complete(OPCODE_READ_BD_ADDR, &local.to_le_bytes());
        t.push_cmd_complete(OPCODE_WRITE_SIMPLE_PAIRING_MODE, &[]);
        t.push_cmd_complete(OPCODE_WRITE_DEFAULT_LINK_POLICY_SETTINGS, &[]);
        t.push_cmd_complete(OPCODE_WRITE_PAGE_SCAN_TYPE, &[]);
        t.push_cmd_complete(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, &[]);
        t.push_cmd_complete(OPCODE_WRITE_SCAN_ENABLE, &[]);

        for _ in 0..8 {
            host.step(&mut t, 0).unwrap();
        }
        assert!(host.is_ready());
        assert_eq!(host.local_addr(), Some(local));

        // Verify hardware-proven parameters:
        assert!(t
            .sent_cmds
            .contains(&(OPCODE_WRITE_DEFAULT_LINK_POLICY_SETTINGS, vec![0x00, 0x00])));
        assert!(t
            .sent_cmds
            .contains(&(OPCODE_WRITE_PAGE_SCAN_TYPE, vec![0x01])));
        assert!(t
            .sent_cmds
            .contains(&(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, vec![0x80, 0x00, 0x24, 0x00])));
        // Passive mode: Page Scan ON (0x02), Inquiry Scan OFF.
        assert!(t
            .sent_cmds
            .contains(&(OPCODE_WRITE_SCAN_ENABLE, vec![0x02])));
    }

    #[test]
    fn explicit_pairing_retries_a_missing_key_without_forgetting_the_bond() {
        let addr = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let other = BdAddr::parse("02:AA:BB:CC:DD:02").unwrap();
        let mut store = KeyStore::in_memory();
        for controller in [addr, other] {
            store
                .upsert(controller, LinkKey([0x42; 16]), 0x04, None)
                .unwrap();
        }
        let mut host = HciHost::with_store(store, true);
        let mut transport = MockTransport::default();

        host.connecting_addrs.insert(addr);
        let mut complete = vec![0, 1, 0];
        complete.extend_from_slice(&addr.to_le_bytes());
        complete.extend_from_slice(&[0x01, 0x00]);
        host.handle_connection_complete(&mut transport, &complete)
            .unwrap();
        host.handle_link_key_request(&mut transport, &addr.to_le_bytes())
            .unwrap();
        assert_eq!(
            transport.sent_cmds.last().unwrap().0,
            OPCODE_LINK_KEY_REQUEST_REPLY
        );

        host.handle_auth_complete(&mut transport, &[0x06, 1, 0])
            .unwrap();
        assert_eq!(
            transport.sent_cmds.last(),
            Some(&(OPCODE_DISCONNECT, vec![1, 0, 0x13]))
        );
        host.handle_disconnection_complete(&mut transport, &[0, 1, 0, 0x16])
            .unwrap();

        host.connecting_addrs.insert(addr);
        host.handle_link_key_request(&mut transport, &addr.to_le_bytes())
            .unwrap();
        assert_eq!(
            transport.sent_cmds.last().unwrap().0,
            OPCODE_LINK_KEY_REQUEST_NEG_REPLY
        );
        host.handle_link_key_request(&mut transport, &other.to_le_bytes())
            .unwrap();
        assert_eq!(
            transport.sent_cmds.last().unwrap().0,
            OPCODE_LINK_KEY_REQUEST_REPLY
        );
        assert!(host.store.contains(addr));

        host.set_pairing_mode(&mut transport, false).unwrap();
        host.handle_link_key_request(&mut transport, &addr.to_le_bytes())
            .unwrap();
        assert_eq!(
            transport.sent_cmds.last().unwrap().0,
            OPCODE_LINK_KEY_REQUEST_REPLY
        );
    }

    #[test]
    fn incoming_joycon_wake_accepts_as_slave_and_completes_hid_channels() {
        let jc = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let mut store = KeyStore::in_memory();
        store
            .upsert(jc, LinkKey([0x42; 16]), 0x04, Some(ControllerKind::JoyConLeft))
            .unwrap();

        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(store, false);
        host.init_phase = InitPhase::Ready;

        // 1. Joy-Con pages host -> HCI Connection Request
        let mut conn_req = vec![EVT_CONNECTION_REQUEST, 10];
        conn_req.extend_from_slice(&jc.to_le_bytes());
        conn_req.extend_from_slice(&[0x08, 0x25, 0x00]); // COD 0x002508
        conn_req.push(0x01); // ACL
        t.inbound.push_back(HciInbound::Event(conn_req));
        host.step(&mut t, 0).unwrap();

        // Must reply Accept Connection Request with role = 0x01 (Remain Slave)!
        let mut expected_accept = jc.to_le_bytes().to_vec();
        expected_accept.push(0x01);
        assert_eq!(
            t.sent_cmds.last(),
            Some(&(OPCODE_ACCEPT_CONNECTION_REQUEST, expected_accept))
        );

        // 2. Connection Complete -> Link Policy 0x0000 + 100 ms Automatic Flush Timeout
        let mut conn_comp = vec![EVT_CONNECTION_COMPLETE, 11, 0x00, 0x01, 0x00];
        conn_comp.extend_from_slice(&jc.to_le_bytes());
        conn_comp.extend_from_slice(&[0x01, 0x00]);
        t.inbound.push_back(HciInbound::Event(conn_comp));
        host.step(&mut t, 0).unwrap();
        assert_eq!(
            t.sent_cmds[t.sent_cmds.len() - 2],
            (OPCODE_WRITE_LINK_POLICY_SETTINGS, vec![0x01, 0x00, 0x00, 0x00])
        );
        assert_eq!(
            t.sent_cmds.last(),
            Some(&(OPCODE_WRITE_AUTOMATIC_FLUSH_TIMEOUT, vec![0x01, 0x00, 0xA0, 0x00]))
        );

        // 3. Link Key Request -> Link Key Reply
        let mut lk_req = vec![EVT_LINK_KEY_REQUEST, 6];
        lk_req.extend_from_slice(&jc.to_le_bytes());
        t.inbound.push_back(HciInbound::Event(lk_req));
        host.step(&mut t, 0).unwrap();
        assert_eq!(t.sent_cmds.last().unwrap().0, OPCODE_LINK_KEY_REQUEST_REPLY);

        // 4. Encryption Change -> enabled
        t.inbound
            .push_back(HciInbound::Event(vec![EVT_ENCRYPTION_CHANGE, 4, 0, 1, 0, 1]));
        host.step(&mut t, 0).unwrap();

        // 5. Joy-Con opens HID-Control (0x0011) + configures
        t.push_acl_l2cap(1, l2cap::build_conn_req(1, PSM_HID_CONTROL, 0x0040));
        host.step(&mut t, 0).unwrap();
        let ctrl_local_cid = host.connections.get(&1).unwrap().control.local_cid;
        t.push_acl_l2cap(1, l2cap::build_conf_req(2, ctrl_local_cid, 800));
        t.push_acl_l2cap(1, l2cap::build_conf_rsp(1, ctrl_local_cid, Some(800)));
        host.step(&mut t, 0).unwrap();
        host.step(&mut t, 0).unwrap();

        // Host must NOT initiate HID-Interrupt on an incoming reconnect!
        assert_eq!(host.connections.get(&1).unwrap().interrupt.local_cid, 0);

        // 6. Joy-Con opens HID-Interrupt (0x0013) + configures
        t.push_acl_l2cap(1, l2cap::build_conn_req(3, PSM_HID_INTERRUPT, 0x0041));
        host.step(&mut t, 0).unwrap();
        let intr_local_cid = host.connections.get(&1).unwrap().interrupt.local_cid;
        t.push_acl_l2cap(1, l2cap::build_conf_req(4, intr_local_cid, 800));
        t.push_acl_l2cap(1, l2cap::build_conf_rsp(2, intr_local_cid, Some(800)));
        host.step(&mut t, 0).unwrap();
        host.step(&mut t, 0).unwrap();

        assert!(host.connections.get(&1).unwrap().hid_ready);
        let connected = host
            .drain_events()
            .any(|e| matches!(e, DirectHciEvent::ControllerConnected { addr, .. } if addr == jc));
        assert!(connected);
    }

    #[test]
    fn early_acl_before_connection_complete_is_replayed() {
        let jc = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let mut store = KeyStore::in_memory();
        store
            .upsert(jc, LinkKey([0x42; 16]), 0x04, Some(ControllerKind::JoyConLeft))
            .unwrap();

        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(store, false);
        host.init_phase = InitPhase::Ready;

        // L2CAP SIG_CONN_REQ arrives on Bulk IN BEFORE EVT_CONNECTION_COMPLETE on Interrupt IN.
        t.push_acl_l2cap(2, l2cap::build_conn_req(1, PSM_HID_CONTROL, 0x0040));
        host.step(&mut t, 0).unwrap();
        assert!(t.sent_acls.is_empty());

        // Now EVT_CONNECTION_COMPLETE arrives for handle 2 -> must replay the buffered L2CAP req.
        let mut conn_comp = vec![EVT_CONNECTION_COMPLETE, 11, 0x00, 0x02, 0x00];
        conn_comp.extend_from_slice(&jc.to_le_bytes());
        conn_comp.extend_from_slice(&[0x01, 0x00]);
        t.inbound.push_back(HciInbound::Event(conn_comp));
        host.step(&mut t, 0).unwrap();

        assert_ne!(host.connections.get(&2).unwrap().control.local_cid, 0);
        // Should have sent CONN_RSP + CONF_REQ on handle 2.
        assert_eq!(t.sent_acls.len(), 2);
        assert_eq!(t.sent_acls[0].0, 2);
    }

    #[test]
    fn inquiry_result_parses_struct_of_arrays_for_multiple_devices() {
        let non_gamepad = BdAddr::parse("11:22:33:44:55:66").unwrap();
        let joycon = BdAddr::parse("70:F0:88:AA:BB:CC").unwrap();

        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(KeyStore::in_memory(), true);
        host.init_phase = InitPhase::Ready;

        // EVT_INQUIRY_RESULT (0x02) with N=2 in Bluetooth Core Spec Struct-of-Arrays layout:
        // N(1), BD_ADDR[2](12), PSRM[2](2), Reserved[2](4), CoD[2](6), ClockOffset[2](4)
        let mut evt = vec![EVT_INQUIRY_RESULT, 29, 2];
        evt.extend_from_slice(&non_gamepad.to_le_bytes());
        evt.extend_from_slice(&joycon.to_le_bytes());
        evt.extend_from_slice(&[0x01, 0x01]); // PSRM[2]
        evt.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // Reserved[2]
        evt.extend_from_slice(&[0x04, 0x04, 0x24]); // CoD[0] = Audio (not gamepad)
        evt.extend_from_slice(&[0x08, 0x25, 0x00]); // CoD[1] = 0x002508 (Joy-Con gamepad!)
        evt.extend_from_slice(&[0x00, 0x00, 0x34, 0x12]); // ClockOffset[2]

        t.inbound.push_back(HciInbound::Event(evt));
        host.step(&mut t, 0).unwrap();

        let create_cmds: Vec<_> = t
            .sent_cmds
            .iter()
            .filter(|(op, _)| *op == OPCODE_CREATE_CONNECTION)
            .collect();
        assert_eq!(create_cmds.len(), 1);
        assert_eq!(&create_cmds[0].1[0..6], &joycon.to_le_bytes());
    }

    #[test]
    fn imu_calibration_attaches_to_input_reports_and_prefers_valid_user_data() {
        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        let addr = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let mut conn =
            Connection::new(1, addr, false, Some(ControllerKind::JoyConRight), None, 1);
        conn.interrupt.local_cid = 0x41;
        conn.inflight_subcmd = Some((SPI_READ, FACTORY_IMU.to_vec(), Instant::now(), 1));
        host.connections.insert(1, conn);

        let build_cal = |gyro_origin: [i16; 3]| -> [u8; 24] {
            let mut out = [0u8; 24];
            let put = |buf: &mut [u8], off: usize, vals: [i16; 3]| {
                for (i, v) in vals.into_iter().enumerate() {
                    buf[off + i * 2..off + i * 2 + 2].copy_from_slice(&v.to_le_bytes());
                }
            };
            put(&mut out, 0, [0, 0, 0]);
            put(&mut out, 6, [16384, 16384, 16384]);
            put(&mut out, 12, gyro_origin);
            put(
                &mut out,
                18,
                gyro_origin.map(|o| o.saturating_add(13371)),
            );
            out
        };

        let mut factory = vec![0; 15];
        factory[0] = 0x21;
        factory[13] = 0x90;
        factory[14] = SPI_READ;
        factory.extend_from_slice(&FACTORY_IMU);
        factory.extend_from_slice(&build_cal([15, -25, 35]));
        host.handle_l2cap_data(1, 0x41, &factory).unwrap();
        assert_eq!(
            host.connections[&1].imu_calibration.unwrap().gyro_origin,
            [15, -25, 35]
        );

        host.connections.get_mut(&1).unwrap().inflight_subcmd =
            Some((SPI_READ, USER_IMU.to_vec(), Instant::now(), 1));
        let mut user = factory[..15].to_vec();
        user.extend_from_slice(&USER_IMU);
        user.extend_from_slice(&[0xB2, 0xA1]);
        user.extend_from_slice(&build_cal([42, -10, 5]));
        host.handle_l2cap_data(1, 0x41, &user).unwrap();
        assert_eq!(
            host.connections[&1].imu_calibration.unwrap().gyro_origin,
            [42, -10, 5]
        );

        let mut input = [0; 49];
        input[0] = 0x30;
        input[19..21].copy_from_slice(&42_i16.to_le_bytes());
        host.handle_l2cap_data(1, 0x41, &input).unwrap();
        let imu = host
            .events
            .iter()
            .find_map(|event| match event {
                DirectHciEvent::InputReport { report, .. } => report.imu,
                _ => None,
            })
            .unwrap();
        assert_eq!(imu.calibration.unwrap().gyro_origin, [42, -10, 5]);
    }

    #[test]
    fn step_drains_multiple_queued_packets_in_one_call() {
        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        host.init_phase = InitPhase::Ready;

        let addr = BdAddr::parse("02:AA:BB:CC:DD:02").unwrap();
        let mut conn =
            Connection::new(1, addr, false, Some(ControllerKind::JoyConLeft), None, 1);
        conn.interrupt.local_cid = 0x41;
        host.connections.insert(1, conn);

        let mut raw = [0u8; 50];
        raw[0] = 0xA1;
        raw[1] = 0x30;
        for _ in 0..3 {
            t.push_acl_l2cap(1, l2cap::wrap_l2cap(0x41, &raw));
        }

        host.step(&mut t, 0).unwrap();
        assert!(t.inbound.is_empty());
        let reports = host
            .drain_events()
            .filter(|e| matches!(e, DirectHciEvent::InputReport { .. }))
            .count();
        assert_eq!(reports, 3);
    }

    #[test]
    fn rumble_respects_acl_flow_control_until_completed_packets_event() {
        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        host.init_phase = InitPhase::Ready;

        let addr = BdAddr::parse("02:AA:BB:CC:DD:03").unwrap();
        let mut conn =
            Connection::new(1, addr, false, Some(ControllerKind::JoyConRight), None, 1);
        conn.hid_ready = true;
        conn.interrupt.remote_cid = 0x45;
        host.connections.insert(1, conn);

        let rumble = [0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40];
        assert!(host.send_rumble(&mut t, addr, rumble).unwrap());
        assert!(host.send_rumble(&mut t, addr, rumble).unwrap());
        // Third consecutive rumble without completion is deferred instead of overflowing ACL TX.
        assert!(!host.send_rumble(&mut t, addr, rumble).unwrap());
        assert_eq!(t.sent_acls.len(), 2);

        // Controller reports 2 completed ACL packets on handle 1.
        t.inbound.push_back(HciInbound::Event(vec![
            EVT_NUMBER_OF_COMPLETED_PACKETS,
            5,
            1, // num_handles
            0x01,
            0x00, // handle 1
            0x02,
            0x00, // 2 completed packets
        ]));
        host.step(&mut t, 0).unwrap();

        assert!(host.send_rumble(&mut t, addr, rumble).unwrap());
        assert_eq!(t.sent_acls.len(), 3);
    }

    #[test]
    fn disables_page_scan_when_all_paired_controllers_connect_and_restores_on_disconnect() {
        let jc = BdAddr::parse("02:AA:BB:CC:DD:04").unwrap();
        let mut store = KeyStore::in_memory();
        store
            .upsert(jc, LinkKey([0x11; 16]), 0x04, Some(ControllerKind::JoyConLeft))
            .unwrap();

        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(store, false);
        host.init_phase = InitPhase::Ready;
        host.scan_mode = ScanMode::FastWake;

        let mut conn = Connection::new(1, jc, false, Some(ControllerKind::JoyConLeft), None, 1);
        conn.control = L2capChannel {
            local_cid: 0x40,
            remote_cid: 0x40,
            local_conf_done: true,
            remote_conf_done: true,
        };
        conn.interrupt = L2capChannel {
            local_cid: 0x41,
            remote_cid: 0x41,
            local_conf_done: true,
            remote_conf_done: true,
        };
        host.connections.insert(1, conn);
        host.check_hid_channels_ready(&mut t, 1).unwrap();

        assert_eq!(host.scan_mode, ScanMode::Playing);
        assert_eq!(t.sent_cmds.last(), Some(&(OPCODE_WRITE_SCAN_ENABLE, vec![0x00])));

        // Disconnecting restores FastWake page scan immediately.
        let disc = vec![EVT_DISCONNECTION_COMPLETE, 4, 0x00, 0x01, 0x00, 0x13];
        t.inbound.push_back(HciInbound::Event(disc));
        host.step(&mut t, 0).unwrap();

        assert_eq!(host.scan_mode, ScanMode::FastWake);
        assert_eq!(t.sent_cmds.last(), Some(&(OPCODE_WRITE_SCAN_ENABLE, vec![0x02])));
    }

    #[test]
    fn restores_fast_page_scan_params_after_light_wake_to_playing_to_fast_wake() {
        let jc1 = BdAddr::parse("02:AA:BB:CC:DD:11").unwrap();
        let jc2 = BdAddr::parse("02:AA:BB:CC:DD:12").unwrap();
        let pro = BdAddr::parse("02:AA:BB:CC:DD:13").unwrap();
        let mut store = KeyStore::in_memory();
        for (addr, kind) in [
            (jc1, ControllerKind::JoyConLeft),
            (jc2, ControllerKind::JoyConRight),
            (pro, ControllerKind::ProController),
        ] {
            store.upsert(addr, LinkKey([0x22; 16]), 0x04, Some(kind)).unwrap();
        }

        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(store, false);
        host.init_phase = InitPhase::Ready;
        host.scan_mode = ScanMode::FastWake;

        let make_ready = |handle: u16, addr: BdAddr, kind: ControllerKind| {
            let mut conn = Connection::new(handle, addr, false, Some(kind), None, 1);
            conn.control = L2capChannel {
                local_cid: 0x40,
                remote_cid: 0x40,
                local_conf_done: true,
                remote_conf_done: true,
            };
            conn.interrupt = L2capChannel {
                local_cid: 0x41,
                remote_cid: 0x41,
                local_conf_done: true,
                remote_conf_done: true,
            };
            conn
        };

        host.connections.insert(1, make_ready(1, jc1, ControllerKind::JoyConLeft));
        host.check_hid_channels_ready(&mut t, 1).unwrap();
        assert_eq!(host.scan_mode, ScanMode::FastWake);

        // 2 of 3 connected -> LightWake (standard non-interlaced scan).
        host.connections.insert(2, make_ready(2, jc2, ControllerKind::JoyConRight));
        host.check_hid_channels_ready(&mut t, 2).unwrap();
        assert_eq!(host.scan_mode, ScanMode::LightWake);
        assert!(!host.fast_page_scan_params);

        // 3 of 3 connected -> Playing (scan off, hardware still holds LightWake params).
        host.connections.insert(3, make_ready(3, pro, ControllerKind::ProController));
        host.check_hid_channels_ready(&mut t, 3).unwrap();
        assert_eq!(host.scan_mode, ScanMode::Playing);
        assert!(!host.fast_page_scan_params);

        // Disconnect 2 controllers -> back to FastWake; must reprogram fast interlaced params.
        t.sent_cmds.clear();
        for handle in [3u8, 2u8] {
            t.inbound.push_back(HciInbound::Event(vec![
                EVT_DISCONNECTION_COMPLETE,
                4,
                0x00,
                handle,
                0x00,
                0x13,
            ]));
        }
        host.step(&mut t, 0).unwrap();

        assert_eq!(host.scan_mode, ScanMode::FastWake);
        assert!(host.fast_page_scan_params);
        assert!(
            t.sent_cmds
                .contains(&(OPCODE_WRITE_PAGE_SCAN_TYPE, vec![0x01]))
        );
        assert!(
            t.sent_cmds
                .contains(&(OPCODE_WRITE_PAGE_SCAN_ACTIVITY, vec![0x80, 0x00, 0x24, 0x00]))
        );
        assert_eq!(t.sent_cmds.last(), Some(&(OPCODE_WRITE_SCAN_ENABLE, vec![0x02])));
    }

    #[test]
    fn nudge_input_mode_sends_standard_report_mode_subcommand() {
        let mut t = MockTransport::default();
        let mut host = HciHost::with_store(KeyStore::in_memory(), false);
        let addr = BdAddr::parse("02:AA:BB:CC:DD:19").unwrap();
        let mut conn = Connection::new(2, addr, false, Some(ControllerKind::JoyConRight), None, 1);
        conn.hid_ready = true;
        conn.interrupt.remote_cid = 0x45;
        host.connections.insert(2, conn);

        assert!(host.nudge_input_mode(&mut t, addr).unwrap());
        assert_eq!(t.sent_acls.len(), 1);
        let (handle, _pb, frame) = &t.sent_acls[0];
        assert_eq!(*handle, 2);
        // L2CAP header (4 bytes) + 0xA2 + 0x01 + pkt_num + 8B neutral rumble + subcmd 0x03 + arg 0x30
        assert_eq!(frame[4], 0xA2);
        assert_eq!(frame[5], 0x01);
        assert_eq!(frame[15], 0x03);
        assert_eq!(frame[16], 0x30);
    }
}
