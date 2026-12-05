//! Bluetooth discovery and pairing run off the GUI thread.

use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender};

#[cfg(any(windows, target_os = "linux", test))]
mod auto_repair;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod radios;
#[cfg(windows)]
mod windows;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoRepairPhase {
    Off,
    Armed,
    Unpairing { name: String },
    WaitingForSync { side: Side },
    Pairing { name: String },
}

impl fmt::Display for AutoRepairPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("Automatic pairing off"),
            Self::Armed => f.write_str("Automatic behavior armed"),
            Self::Unpairing { name } => write!(f, "Removing pairing for {name}"),
            Self::WaitingForSync { side } => write!(
                f,
                "Waiting for {side} Joy-Con: hold SYNC to enter pairing mode"
            ),
            Self::Pairing { name } => write!(f, "Automatically pairing {name}"),
        }
    }
}

/// Read-only Windows radio evidence. No state here requests or changes power.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdapterState {
    Checking,
    On,
    Off,
    Disabled,
    Unavailable,
    Unknown(String),
}

impl AdapterState {
    /// Only an observed powered-on Bluetooth radio permits a mutation.
    pub fn allows_mutation(&self) -> bool {
        matches!(self, Self::On)
    }
}

impl fmt::Display for AdapterState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Checking => f.write_str("Checking Bluetooth radio"),
            Self::On => f.write_str("Bluetooth on"),
            Self::Off => f.write_str(if cfg!(target_os = "linux") {
                "Bluetooth off. Turn on Bluetooth in system settings."
            } else {
                "Bluetooth off. Turn on Bluetooth in Windows."
            }),
            Self::Disabled => f.write_str(
                "Bluetooth disabled. Check the hardware switch, airplane mode, or device policy.",
            ),
            Self::Unavailable => f.write_str(
                "No accessible Bluetooth radio. This doesn't prove that no adapter is installed.",
            ),
            Self::Unknown(detail) => write!(f, "Bluetooth state unknown: {detail}"),
        }
    }
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn aggregate_adapter_states(states: &[AdapterState]) -> AdapterState {
    if states.iter().any(AdapterState::allows_mutation) {
        return AdapterState::On;
    }
    if states.is_empty() {
        return AdapterState::Unavailable;
    }
    if let Some(detail) = states.iter().find_map(|state| match state {
        AdapterState::Unknown(detail) => Some(detail),
        _ => None,
    }) {
        return AdapterState::Unknown(detail.clone());
    }
    if states.contains(&AdapterState::Checking) {
        return AdapterState::Checking;
    }
    if states
        .iter()
        .any(|state| matches!(state, AdapterState::Unavailable))
    {
        return AdapterState::Unknown("Some Bluetooth radios couldn't be observed.".into());
    }
    if states.contains(&AdapterState::Off) {
        AdapterState::Off
    } else {
        AdapterState::Disabled
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    Left,
    Right,
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Left => "Left",
            Self::Right => "Right",
        })
    }
}

/// Whether Windows currently exposes an enabled HID interface for this container.
/// This is not a Bluetooth connection or input-report health claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HidStatus {
    Available,
    Unavailable,
    Unknown,
}

impl fmt::Display for HidStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Available => "HID available",
            Self::Unavailable => "HID unavailable",
            Self::Unknown => "HID unknown",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub side: Side,
    pub paired: bool,
    pub can_pair: bool,
    /// OS-reported Classic Bluetooth link state, separate from HID availability.
    pub bluetooth_connected: Option<bool>,
    pub hid_status: HidStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub devices: Vec<Device>,
    pub scanning: bool,
    pub supported: bool,
    pub adapter: AdapterState,
    pub auto_repair: bool,
    pub auto_pair_any: bool,
    pub auto_repair_phase: AutoRepairPhase,
    /// Device ID with a pending pairing or removal operation.
    pub busy: Option<String>,
    /// Remaining seconds in an active bounded "+ Pair Joy-Con" auto-pair window.
    pub pairing_seconds_left: Option<u32>,
    /// Linux BlueZ Fast Page Scan (`fast-connectable`) status on the active adapter:
    /// `Some(true)` = enabled, `Some(false)` = supported but not yet enabled, `None` = N/A.
    pub bluez_fast_connectable: Option<bool>,
}

// The Windows/Linux default is supported=true, unlike a derived boolean default.
#[allow(clippy::derivable_impls)]
impl Default for Snapshot {
    fn default() -> Self {
        Self {
            devices: Vec::new(),
            scanning: false,
            supported: cfg!(any(windows, target_os = "linux")),
            adapter: if cfg!(any(windows, target_os = "linux")) {
                AdapterState::Checking
            } else {
                AdapterState::Unavailable
            },
            auto_repair: false,
            auto_pair_any: false,
            auto_repair_phase: AutoRepairPhase::Off,
            busy: None,
            pairing_seconds_left: None,
            bluez_fast_connectable: None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Command {
    Scan,
    /// Open a bounded auto-pairing window (in seconds) that discovers and pairs
    /// any Joy-Con in SYNC mode without manual clicks.
    BeginPairingWindow(u64),
    /// Close an active auto-pairing window early.
    CancelPairingWindow,
    /// The caller must obtain informed consent before enabling automatic removal.
    SetAutoRepair(bool),
    /// The caller enables pairing any discovered unpaired Joy-Con in pairing mode.
    SetAutoPairAny(bool),
    Pair(String),
    /// Disconnect an active Bluetooth link (puts a connected Joy-Con to sleep on Linux BlueZ).
    Disconnect(String),
    #[cfg(target_os = "linux")]
    DisconnectForDirectHci(Vec<String>, Sender<Result<(), String>>),
    #[cfg(target_os = "linux")]
    RemoveBondAfterDirectPairing {
        controller: crate::direct_hci::BdAddr,
        adapter: crate::direct_hci::BdAddr,
    },
    #[cfg(target_os = "linux")]
    Shutdown,
    /// The caller must obtain explicit confirmation before sending this command.
    Unpair(String),
}

#[derive(Clone, Debug)]
pub enum Event {
    Snapshot(Snapshot),
    #[cfg(target_os = "linux")]
    BluezBondRemoved(String),
    #[cfg(target_os = "linux")]
    NewBluezPairing(crate::direct_hci::BdAddr),
    Error(String),
    Notice(String),
}

pub struct BluetoothService {
    commands: Sender<Command>,
    events: Receiver<Event>,
    #[cfg(target_os = "linux")]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl BluetoothService {
    /// Starts discovery automatically. Windows work never executes on the caller.
    pub fn start() -> Self {
        Self::start_with_auto_scan(true)
    }

    pub fn start_with_auto_scan(auto_scan: bool) -> Self {
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = auto_scan;
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        #[cfg(windows)]
        if let Err(error) = std::thread::Builder::new()
            .name("joypair-bluetooth".into())
            .spawn({
                let event_tx = event_tx.clone();
                move || windows::run(command_rx, event_tx, auto_scan)
            })
        {
            let _ = event_tx.send(Event::Error(format!(
                "Couldn't start Bluetooth worker: {error}"
            )));
        }
        #[cfg(target_os = "linux")]
        let worker = match std::thread::Builder::new()
            .name("joypair-bluetooth".into())
            .spawn({
                let event_tx = event_tx.clone();
                move || linux::run(command_rx, event_tx, auto_scan)
            })
        {
            Ok(worker) => Some(worker),
            Err(error) => {
                let _ = event_tx.send(Event::Error(format!(
                    "Couldn't start Linux BlueZ Bluetooth worker: {error}"
                )));
                None
            }
        };
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            drop(command_rx);
            let _ = event_tx.send(Event::Snapshot(Snapshot::default()));
            let _ = event_tx.send(Event::Notice(
                "Bluetooth pairing is available on Windows and Linux.".into(),
            ));
        }
        Self {
            commands,
            events,
            #[cfg(target_os = "linux")]
            worker,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn command_sender(&self) -> Sender<Command> {
        self.commands.clone()
    }

    pub fn send(&self, command: Command) -> Result<(), String> {
        self.commands
            .send(command)
            .map_err(|_| "Bluetooth worker isn't available.".into())
    }

    pub fn drain_events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn joycon_side(name: &str) -> Option<Side> {
    match name.trim() {
        "Joy-Con (L)" => Some(Side::Left),
        "Joy-Con (R)" => Some(Side::Right),
        _ => None,
    }
}

/// Normalize a complete Bluetooth address, never a substring of an interface ID.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn normalize_address(value: &str) -> Option<String> {
    let value = value.trim();
    let value = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    let normalized: String = value
        .chars()
        .filter(|ch| *ch != ':' && *ch != '-')
        .collect();
    if normalized.len() != 12 || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    if normalized == "000000000000" {
        return None;
    }
    Some(normalized.to_ascii_uppercase())
}

/// Classic AEP IDs encode the remote address after the final hyphen. Parse
/// only the complete suffix, never an address-looking substring from a path.
#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn address_from_id(id: &str) -> Option<String> {
    if !id.starts_with("Bluetooth#Bluetooth") {
        return None;
    }
    let (_, suffix) = id.rsplit_once('-')?;
    normalize_address(suffix)
}

/// Correlation must be explicit; pairing alone provides no HID evidence.
#[cfg(any(windows, test))]
pub(crate) fn hid_status(
    container: Option<&str>,
    hid_containers: &[String],
    enumerated: bool,
) -> HidStatus {
    let Some(container) = container.filter(|id| !id.is_empty()) else {
        return HidStatus::Unknown;
    };
    if hid_containers
        .iter()
        .any(|id| id.eq_ignore_ascii_case(container))
    {
        HidStatus::Available
    } else if enumerated {
        HidStatus::Unavailable
    } else {
        HidStatus::Unknown
    }
}

#[cfg(target_os = "linux")]
impl Drop for BluetoothService {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_id_address_fallback_uses_only_complete_remote_suffix() {
        assert_eq!(
            address_from_id("Bluetooth#Bluetoothbc:12:34:56:78:90-02:aa:bb:cc:dd:02").as_deref(),
            Some("02AABBCCDD02")
        );
        for id in [
            "",
            "Bluetooth#Bluetooth02:aa:bb:cc:dd:02",
            "Bluetooth#Bluetoothhost-02:aa:bb:cc:dd",
            "Bluetooth#Bluetoothhost-02:aa:bb:cc:dd:02_extra",
            "HID#host-02:aa:bb:cc:dd:02",
            "Bluetooth#Bluetoothhost-00:00:00:00:00:00",
        ] {
            assert_eq!(address_from_id(id), None);
        }
    }

    #[test]
    fn only_known_on_radio_allows_mutation() {
        assert!(AdapterState::On.allows_mutation());
        for state in [
            AdapterState::Checking,
            AdapterState::Off,
            AdapterState::Disabled,
            AdapterState::Unavailable,
            AdapterState::Unknown("Access denied".into()),
        ] {
            assert!(!state.allows_mutation());
        }
        assert!(
            AdapterState::Off
                .to_string()
                .contains("Turn on Bluetooth in")
        );
        assert!(
            AdapterState::Unknown("Access denied".into())
                .to_string()
                .contains("Access denied")
        );
        assert!(
            AdapterState::Unavailable
                .to_string()
                .contains("doesn't prove")
        );
    }

    #[test]
    fn multiple_radios_require_actual_on_evidence() {
        assert_eq!(aggregate_adapter_states(&[]), AdapterState::Unavailable);
        assert_eq!(
            aggregate_adapter_states(&[AdapterState::Off, AdapterState::Disabled]),
            AdapterState::Off
        );
        assert_eq!(
            aggregate_adapter_states(&[AdapterState::Disabled, AdapterState::Disabled]),
            AdapterState::Disabled
        );
        assert_eq!(
            aggregate_adapter_states(&[AdapterState::Off, AdapterState::On]),
            AdapterState::On
        );
        let unknown = AdapterState::Unknown("State read failed".into());
        assert_eq!(
            aggregate_adapter_states(&[AdapterState::Off, unknown.clone()]),
            unknown
        );
        assert_eq!(
            aggregate_adapter_states(&[
                AdapterState::Unknown("Access denied".into()),
                AdapterState::On
            ]),
            AdapterState::On
        );
        assert_eq!(
            aggregate_adapter_states(&[AdapterState::Checking, AdapterState::Off]),
            AdapterState::Checking
        );
    }

    #[test]
    fn recognizes_only_expected_joycon_names() {
        assert_eq!(joycon_side("Joy-Con (L)"), Some(Side::Left));
        assert_eq!(joycon_side(" Joy-Con (R) "), Some(Side::Right));
        assert_eq!(joycon_side("Pro Controller"), None);
        assert_eq!(joycon_side("Not Joy-Con (L)"), None);
    }

    #[test]
    fn addresses_require_all_twelve_hex_digits() {
        assert_eq!(
            normalize_address("ab:cd:01:23:45:67"),
            Some("ABCD01234567".into())
        );
        assert_eq!(
            normalize_address("0xABCD01234567"),
            Some("ABCD01234567".into())
        );
        assert_eq!(
            normalize_address("AB-CD-01-23-45-67"),
            Some("ABCD01234567".into())
        );
        for invalid in [
            "",
            "123456",
            "000000000000",
            "xxABCD01234567",
            "ABCD0123456Z",
            "prefix_ABCD01234567_suffix",
        ] {
            assert_eq!(normalize_address(invalid), None);
        }
    }

    #[test]
    fn hid_requires_matching_container_not_pairing() {
        let hid = vec!["container-a".to_string()];
        assert_eq!(
            hid_status(Some("CONTAINER-A"), &hid, true),
            HidStatus::Available
        );
        assert_eq!(
            hid_status(Some("container-b"), &hid, true),
            HidStatus::Unavailable
        );
        assert_eq!(hid_status(None, &hid, true), HidStatus::Unknown);
        assert_eq!(hid_status(Some(""), &hid, true), HidStatus::Unknown);
        assert_eq!(
            hid_status(Some("container-b"), &hid, false),
            HidStatus::Unknown
        );
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    #[test]
    fn unsupported_service_is_explicit_and_nonblocking() {
        let service = BluetoothService::start();
        let events = service.drain_events();
        assert!(events.iter().any(|event| matches!(event, Event::Snapshot(s) if !s.supported && !s.scanning && s.devices.is_empty())));
        assert!(service.send(Command::Scan).is_err());
    }
}
