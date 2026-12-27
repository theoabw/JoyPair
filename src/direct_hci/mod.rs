//! Pure-Rust, cross-platform Bluetooth Classic Direct HCI host for Nintendo
//! Switch Joy-Cons and Pro Controllers.
//!
//! Architecture:
//! - `hci.rs`: OS-independent Bluetooth Classic HCI + SSP Just Works + passive
//!   Interlaced Page Scan `(0x0080, 0x0024)` + `HCI_ROLE_SLAVE` (`role=0x01`) +
//!   `link_policy=0` state machine.
//! - `l2cap.rs`: Minimal L2CAP signaling (`PSM 0x0011` HID Control & `PSM 0x0013`
//!   HID Interrupt), ACL reassembly, and Joy-Con 49-byte `OUTPUT 0x01` setup.
//! - `store.rs`: Persistent link-key database per local adapter BD_ADDR
//!   (DPAPI-encrypted on Windows, `0600` file on Linux).
//! - `firmware.rs`: Warm-boot check + local Windows `DriverStore` OEM firmware
//!   loader (Realtek `RTBTCore` + zero-firmware generic/CSR adapters).
//! - `transport_winusb.rs` (Windows): Inbox `WinUSB.sys` HCI transport.
//! - `transport_linux.rs` (Linux): `AF_BLUETOOTH` + `HCI_CHANNEL_USER` socket.

#[cfg(windows)]
pub mod driver_winusb;
pub mod firmware;
pub mod hci;
pub mod l2cap;
pub(crate) mod power;
pub mod service;
pub mod store;
#[cfg(target_os = "linux")]
pub mod transport_linux;
#[cfg(windows)]
pub mod transport_winusb;

use std::fmt;

use crate::input::{ControllerKind, ParsedReport};

/// 6-byte Bluetooth Classic address stored in canonical display order
/// (`[b5, b4, b3, b2, b1, b0]`, i.e. `02:AA:BB:CC:DD:01`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct BdAddr(pub [u8; 6]);

impl BdAddr {
    /// Parse a wire-order (little-endian) 6-byte BD_ADDR from an HCI packet.
    pub fn from_le_bytes(le: [u8; 6]) -> Self {
        Self([le[5], le[4], le[3], le[2], le[1], le[0]])
    }

    /// Encode into wire-order (little-endian) 6 bytes for an HCI command.
    pub fn to_le_bytes(self) -> [u8; 6] {
        [
            self.0[5], self.0[4], self.0[3], self.0[2], self.0[1], self.0[0],
        ]
    }

    pub fn parse(text: &str) -> Option<Self> {
        let cleaned: String = text
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect();
        if cleaned.len() != 12 {
            return None;
        }
        let mut bytes = [0u8; 6];
        for (i, slot) in bytes.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&cleaned[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }

    pub fn filename_token(self) -> String {
        format!(
            "{:02X}-{:02X}-{:02X}-{:02X}-{:02X}-{:02X}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

impl fmt::Display for BdAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

impl fmt::Debug for BdAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BdAddr({self})")
    }
}

/// 128-bit Bluetooth Classic link key. Always redacted in Debug/Display output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkKey(pub [u8; 16]);

impl fmt::Debug for LinkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LinkKey([REDACTED])")
    }
}

/// Inbound HCI packet received from the Bluetooth controller transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HciInbound {
    /// Raw HCI Event packet (`[event_code, param_len, params...]`).
    Event(Vec<u8>),
    /// Raw HCI ACL Data packet (`[handle_flags_lo, handle_flags_hi, len_lo, len_hi, payload...]`).
    Acl(Vec<u8>),
}

/// OS-agnostic HCI transport abstraction (WinUSB on Windows, `HCI_CHANNEL_USER` on Linux).
pub trait HciTransport: Send {
    fn send_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<(), String>;
    fn send_acl(&mut self, handle: u16, pb_flag: u8, payload: &[u8]) -> Result<(), String>;
    fn poll_packet(&mut self, timeout_ms: u32) -> Result<Option<HciInbound>, String>;
}

/// Discovered USB or Linux Bluetooth adapter candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterInfo {
    /// Stable identifier (USB device path on Windows, `hci0` on Linux).
    pub id: String,
    /// Windows PnP device instance ID (e.g. `USB\VID_0BDA&PID_B850\...`) used for
    /// non-destructive WinUSB bind/restore. `None` on Linux.
    pub instance_id: Option<String>,
    pub label: String,
    pub vid: u16,
    pub pid: u16,
    /// True if already bound to a direct-access transport (WinUSB on Windows,
    /// `HCI_CHANNEL_USER`-capable on Linux).
    pub direct_ready: bool,
    /// `Some(true)` for a removable external USB dongle, `Some(false)` for a
    /// built-in/fixed motherboard radio, `None` when the OS doesn't report it.
    pub is_external: Option<bool>,
    pub driver_hint: String,
}

/// Order adapters so ready external dongles come first, followed by other
/// external dongles, unknown-topology adapters, and built-in radios last.
pub fn sort_adapters(adapters: &mut [AdapterInfo]) {
    fn key(info: &AdapterInfo) -> (bool, u8, &str) {
        let ext_rank = match info.is_external {
            Some(true) => 0u8,
            None => 1u8,
            Some(false) => 2u8,
        };
        (!info.direct_ready, ext_rank, info.id.as_str())
    }
    adapters.sort_by(|a, b| key(a).cmp(&key(b)));
}

/// High-level events emitted by `HciHost` to the CLI, UI, or virtual gamepad sink.
#[derive(Clone, Debug)]
pub enum DirectHciEvent {
    AdapterReady {
        local_addr: BdAddr,
    },
    ControllerConnected {
        addr: BdAddr,
        kind: ControllerKind,
        reconnect_ms: Option<u32>,
    },
    ControllerIdentified {
        addr: BdAddr,
        kind: ControllerKind,
    },
    SetupComplete {
        addr: BdAddr,
    },
    ControllerDisconnected {
        addr: BdAddr,
        reason: u8,
    },
    InputReport {
        addr: BdAddr,
        kind: ControllerKind,
        report: ParsedReport,
    },
    /// Raw Bluetooth HID Interrupt input report (`0xA1` prefix stripped) once
    /// initial Joy-Con setup has finished. Used on Linux `/dev/uhid` to expose
    /// authentic Switch Joy-Con / Pro Controller HID devices to Steam & SDL.
    RawHidReport {
        addr: BdAddr,
        kind: ControllerKind,
        report: Vec<u8>,
    },
    PairingStored {
        addr: BdAddr,
        kind: Option<ControllerKind>,
    },
    Log(String),
}

/// List available Bluetooth adapters on the current platform.
pub fn list_adapters() -> Result<Vec<AdapterInfo>, String> {
    #[cfg(windows)]
    {
        transport_winusb::enumerate_adapters()
    }
    #[cfg(target_os = "linux")]
    {
        transport_linux::enumerate_adapters()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        Err("Direct HCI is supported on Windows (WinUSB) and Linux (HCI_CHANNEL_USER).".into())
    }
}

/// Open a direct HCI transport for the selected adapter (or the first direct-ready
/// adapter if `adapter_id` is `None`).
pub fn open_transport(adapter_id: Option<&str>) -> Result<(Box<dyn HciTransport>, AdapterInfo), String> {
    #[cfg(windows)]
    {
        let (transport, info) = transport_winusb::WinUsbHciTransport::open(adapter_id)?;
        Ok((Box::new(transport), info))
    }
    #[cfg(target_os = "linux")]
    {
        let (transport, info) = transport_linux::LinuxHciTransport::open(adapter_id)?;
        Ok((Box::new(transport), info))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = adapter_id;
        Err("Direct HCI is supported on Windows (WinUSB) and Linux (HCI_CHANNEL_USER).".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bd_addr_round_trips_le_and_string() {
        let addr = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        assert_eq!(addr.to_string(), "02:AA:BB:CC:DD:01");
        assert_eq!(addr.to_le_bytes(), [0x01, 0xDD, 0xCC, 0xBB, 0xAA, 0x02]);
        assert_eq!(BdAddr::from_le_bytes(addr.to_le_bytes()), addr);
        assert_eq!(addr.filename_token(), "02-AA-BB-CC-DD-01");
    }

    #[test]
    fn link_key_debug_is_redacted() {
        let key = LinkKey([0xAB; 16]);
        let formatted = format!("{key:?}");
        assert!(!formatted.contains("AB"));
        assert!(!formatted.contains("171"));
        assert!(formatted.contains("REDACTED"));
    }

    #[test]
    fn sort_adapters_prefers_external_dongles_over_builtin() {
        let mut adapters = vec![
            AdapterInfo {
                id: "hci0".into(),
                instance_id: Some("hci0".into()),
                label: "Built-in Realtek".into(),
                vid: 0x0BDA,
                pid: 0x4853,
                direct_ready: false,
                is_external: Some(false),
                driver_hint: "BlueZ".into(),
            },
            AdapterInfo {
                id: "hci1".into(),
                instance_id: Some("hci1".into()),
                label: "ASUS USB-BT500".into(),
                vid: 0x0B05,
                pid: 0x190E,
                direct_ready: false,
                is_external: Some(true),
                driver_hint: "BlueZ".into(),
            },
        ];
        sort_adapters(&mut adapters);
        assert_eq!(adapters[0].id, "hci1");
        assert_eq!(adapters[1].id, "hci0");
    }
}
