use super::auto_repair::{
    AutoRepair, CandidateDecision, Observation, Step as AutoStep, SyncRefresh, Token as AutoToken,
};
use super::radios::RadioMonitor;
use super::{AdapterState, Command, Device, Event, Snapshot, hid_status, joycon_side};
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use windows::Devices::Bluetooth::BluetoothDevice;
use windows::Devices::Enumeration::{
    DeviceInformation, DeviceInformationCustomPairing, DeviceInformationKind,
    DeviceInformationUpdate, DevicePairingKinds, DevicePairingRequestedEventArgs,
    DevicePairingResult, DevicePairingResultStatus, DeviceUnpairingResult,
    DeviceUnpairingResultStatus, DeviceWatcher, DeviceWatcherStatus,
};
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HSTRING, IInspectable, Interface, Result};
use windows_future::{AsyncStatus, IAsyncOperation};

const CLASSIC_AQS: &str =
    "System.Devices.Aep.ProtocolId:=\"{e0cbf06c-cd8b-4647-bb8a-263b43f0f974}\"";
const HID_AQS: &str =
    "System.Devices.InterfaceClassGuid:=\"{4d1e55b2-f16f-11cf-88cb-001111000030}\"";
const CONTAINER: &str = "System.Devices.ContainerId";
const AEP_ADDRESS: &str = "System.Devices.Aep.DeviceAddress";
const BT_ADDRESS: &str = "System.DeviceInterface.Bluetooth.DeviceAddress";
const CONNECTED: &str = "System.Devices.Aep.IsConnected";
const PROPERTIES: &[&str] = &[
    CONTAINER,
    AEP_ADDRESS,
    BT_ADDRESS,
    CONNECTED,
    "System.Devices.Aep.IsPresent",
    "System.Devices.InterfaceEnabled",
];
const OPERATION_TIMEOUT: Duration = Duration::from_secs(45);

fn pair_result(status: DevicePairingResultStatus) -> String {
    use DevicePairingResultStatus as S;
    let name = match status {
        S::Paired => "Paired",
        S::NotReadyToPair => "NotReadyToPair",
        S::NotPaired => "NotPaired",
        S::AlreadyPaired => "AlreadyPaired",
        S::ConnectionRejected => "ConnectionRejected",
        S::TooManyConnections => "TooManyConnections",
        S::HardwareFailure => "HardwareFailure",
        S::AuthenticationTimeout => "AuthenticationTimeout",
        S::AuthenticationNotAllowed => "AuthenticationNotAllowed",
        S::AuthenticationFailure => "AuthenticationFailure",
        S::NoSupportedProfiles => "NoSupportedProfiles",
        S::ProtectionLevelCouldNotBeMet => "ProtectionLevelCouldNotBeMet",
        S::AccessDenied => "AccessDenied",
        S::InvalidCeremonyData => "InvalidCeremonyData",
        S::PairingCanceled => "PairingCanceled",
        S::OperationAlreadyInProgress => "OperationAlreadyInProgress",
        S::RequiredHandlerNotRegistered => "RequiredHandlerNotRegistered",
        S::RejectedByHandler => "RejectedByHandler",
        S::RemoteDeviceHasAssociation => "RemoteDeviceHasAssociation",
        S::Failed => "Failed",
        _ => "Unknown",
    };
    format!("{name} ({})", status.0)
}

fn remove_result(status: DeviceUnpairingResultStatus) -> String {
    use DeviceUnpairingResultStatus as S;
    let name = match status {
        S::Unpaired => "Unpaired",
        S::AlreadyUnpaired => "AlreadyUnpaired",
        S::OperationAlreadyInProgress => "OperationAlreadyInProgress",
        S::AccessDenied => "AccessDenied",
        S::Failed => "Failed",
        _ => "Unknown",
    };
    format!("{name} ({})", status.0)
}

fn pair_outcome(status: DevicePairingResultStatus) -> (bool, String) {
    let success = matches!(
        status,
        DevicePairingResultStatus::Paired | DevicePairingResultStatus::AlreadyPaired
    );
    let detail = if status == DevicePairingResultStatus::Failed
        || pair_result(status).starts_with("Unknown")
    {
        ". Unknown failure; Windows provided no further detail."
    } else {
        ""
    };
    (
        success,
        format!(
            "Pair {}: {}{detail}",
            if success { "completed" } else { "failed" },
            pair_result(status)
        ),
    )
}

fn remove_outcome(status: DeviceUnpairingResultStatus) -> (bool, String) {
    let success = matches!(
        status,
        DeviceUnpairingResultStatus::Unpaired | DeviceUnpairingResultStatus::AlreadyUnpaired
    );
    let detail = if status == DeviceUnpairingResultStatus::Failed
        || remove_result(status).starts_with("Unknown")
    {
        ". Unknown failure; Windows provided no further detail."
    } else {
        ""
    };
    (
        success,
        format!(
            "Remove {}: {}{detail}",
            if success { "completed" } else { "failed" },
            remove_result(status)
        ),
    )
}

fn cancellation_result(result: Result<()>) -> String {
    match result {
        Ok(()) => "Cancellation was requested".into(),
        Err(error) => format!("Cancellation request failed (WinRT API): {error}"),
    }
}

// Diagnostics retain unavailable properties and their actual API errors instead
// of turning missing evidence into a false address, presence, or link state.
fn diagnostic_property(info: &DeviceInformation, name: &str, is_boolean: bool) -> String {
    let result = (|| -> Result<String> {
        let value: IPropertyValue = info.Properties()?.Lookup(&HSTRING::from(name))?.cast()?;
        if is_boolean {
            Ok(value.GetBoolean()?.to_string())
        } else {
            Ok(value.GetString()?.to_string())
        }
    })();
    match result {
        Ok(value) => value,
        Err(error) => format!("Unavailable (WinRT API): {error}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Aep,
    Bluetooth,
    Hid,
}

impl Kind {
    fn index(self) -> usize {
        match self {
            Self::Aep => 0,
            Self::Bluetooth => 1,
            Self::Hid => 2,
        }
    }
}

#[derive(Clone)]
struct WatchSender {
    tx: Sender<(u64, WatchEvent)>,
    generation: u64,
}
impl WatchSender {
    fn send(
        &self,
        event: WatchEvent,
    ) -> std::result::Result<(), mpsc::SendError<(u64, WatchEvent)>> {
        self.tx.send((self.generation, event))
    }
}

enum WatchEvent {
    Added(Kind, DeviceInformation),
    Updated(Kind, DeviceInformationUpdate),
    Removed(Kind, String),
    Complete(Kind),
    Stopped(Kind, bool),
    Error(String),
}

/// Owns every event registration. Partial construction is safe to drop too.
struct WatchRegistration {
    watcher: DeviceWatcher,
    added: Option<i64>,
    updated: Option<i64>,
    removed: Option<i64>,
    complete: Option<i64>,
    stopped: Option<i64>,
}

impl Drop for WatchRegistration {
    fn drop(&mut self) {
        // Stop first, then revoke callbacks. In-flight callbacks only own a sender.
        let _ = self.watcher.Stop();
        if let Some(token) = self.added {
            let _ = self.watcher.RemoveAdded(token);
        }
        if let Some(token) = self.updated {
            let _ = self.watcher.RemoveUpdated(token);
        }
        if let Some(token) = self.removed {
            let _ = self.watcher.RemoveRemoved(token);
        }
        if let Some(token) = self.complete {
            let _ = self.watcher.RemoveEnumerationCompleted(token);
        }
        if let Some(token) = self.stopped {
            let _ = self.watcher.RemoveStopped(token);
        }
    }
}

fn properties() -> windows_collections::IIterable<HSTRING> {
    PROPERTIES
        .iter()
        .map(|name| HSTRING::from(*name))
        .collect::<Vec<_>>()
        .into()
}

fn make_watcher(kind: Kind, tx: WatchSender) -> Result<WatchRegistration> {
    let aqs = match kind {
        Kind::Aep => HSTRING::from(CLASSIC_AQS),
        Kind::Bluetooth => BluetoothDevice::GetDeviceSelector()?,
        Kind::Hid => HSTRING::from(HID_AQS),
    };
    let device_kind = if kind == Kind::Aep {
        DeviceInformationKind::AssociationEndpoint
    } else {
        DeviceInformationKind::DeviceInterface
    };
    let watcher = DeviceInformation::CreateWatcherWithKindAqsFilterAndAdditionalProperties(
        &aqs,
        &properties(),
        device_kind,
    )?;
    let mut registration = WatchRegistration {
        watcher,
        added: None,
        updated: None,
        removed: None,
        complete: None,
        stopped: None,
    };
    let sender = tx.clone();
    registration.added = Some(registration.watcher.Added(&TypedEventHandler::<
        DeviceWatcher,
        DeviceInformation,
    >::new(move |_, info| {
        if let Some(info) = info.as_ref() {
            let _ = sender.send(WatchEvent::Added(kind, info.clone()));
        }
        Ok(())
    }))?);
    let sender = tx.clone();
    registration.updated = Some(registration.watcher.Updated(&TypedEventHandler::<
        DeviceWatcher,
        DeviceInformationUpdate,
    >::new(move |_, update| {
        if let Some(update) = update.as_ref() {
            let _ = sender.send(WatchEvent::Updated(kind, update.clone()));
        }
        Ok(())
    }))?);
    let sender = tx.clone();
    registration.removed = Some(registration.watcher.Removed(&TypedEventHandler::<
        DeviceWatcher,
        DeviceInformationUpdate,
    >::new(move |_, update| {
        if let Some(update) = update.as_ref() {
            match update.Id() {
                Ok(id) => {
                    let _ = sender.send(WatchEvent::Removed(kind, id.to_string()));
                }
                Err(error) => {
                    let _ = sender.send(WatchEvent::Error(format!(
                        "Device removal notification failed: {error}"
                    )));
                }
            }
        }
        Ok(())
    }))?);
    let sender = tx.clone();
    registration.complete = Some(registration.watcher.EnumerationCompleted(
        &TypedEventHandler::<DeviceWatcher, IInspectable>::new(move |_, _| {
            let _ = sender.send(WatchEvent::Complete(kind));
            Ok(())
        }),
    )?);
    registration.stopped = Some(registration.watcher.Stopped(&TypedEventHandler::<
        DeviceWatcher,
        IInspectable,
    >::new(move |watcher, _| {
        let aborted = watcher.as_ref().and_then(|watcher| watcher.Status().ok())
            == Some(DeviceWatcherStatus::Aborted);
        let _ = tx.send(WatchEvent::Stopped(kind, aborted));
        Ok(())
    }))?);
    registration.watcher.Start()?;
    Ok(registration)
}

struct PairingRegistration {
    custom: DeviceInformationCustomPairing,
    token: i64,
}
impl Drop for PairingRegistration {
    fn drop(&mut self) {
        let _ = self.custom.RemovePairingRequested(self.token);
    }
}

#[derive(Clone, Copy)]
enum Action {
    Pair,
    Remove,
}
impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Pair => "Pair",
            Self::Remove => "Remove",
        }
    }
}

enum Operation {
    Resolve(IAsyncOperation<DeviceInformation>, Action),
    Pair(IAsyncOperation<DevicePairingResult>, PairingRegistration),
    Remove(IAsyncOperation<DeviceUnpairingResult>),
    Refresh(IAsyncOperation<DeviceInformation>, String),
}

impl Operation {
    fn stage(&self) -> &'static str {
        match self {
            Self::Resolve(_, _) => "resolve",
            Self::Pair(_, _) => "pair",
            Self::Remove(_) => "remove",
            Self::Refresh(_, _) => "reconciliation",
        }
    }

    fn status(&self) -> Result<AsyncStatus> {
        match self {
            Self::Resolve(op, _) | Self::Refresh(op, _) => op.Status(),
            Self::Pair(op, _) => op.Status(),
            Self::Remove(op) => op.Status(),
        }
    }
    fn cancel(&self) -> Result<()> {
        match self {
            Self::Resolve(op, _) | Self::Refresh(op, _) => op.Cancel(),
            Self::Pair(op, _) => op.Cancel(),
            Self::Remove(op) => op.Cancel(),
        }
    }
}

struct Pending {
    id: String,
    operation: Operation,
    started: Instant,
    status_error: Option<String>,
    deadline: Instant,
    timed_out: bool,
    automatic: Option<AutoToken>,
}

struct Worker {
    events: Sender<Event>,
    notifications: Sender<(u64, WatchEvent)>,
    generation: u64,
    watchers: Vec<WatchRegistration>,
    devices: [BTreeMap<String, DeviceInformation>; 3],
    enumerated: [bool; 3],
    healthy: [bool; 3],
    radios: RadioMonitor,
    wants_discovery: bool,
    auto_repair: AutoRepair,
    sync_refresh: SyncRefresh,
    candidate_decisions: Vec<CandidateDecision>,
    pending: Option<Pending>,
}

fn value(info: &DeviceInformation, name: &str) -> Option<IPropertyValue> {
    info.Properties()
        .ok()?
        .Lookup(&HSTRING::from(name))
        .ok()?
        .cast()
        .ok()
}
fn boolean(info: &DeviceInformation, name: &str) -> Option<bool> {
    value(info, name)?.GetBoolean().ok()
}
fn address(info: &DeviceInformation, name: &str) -> Option<String> {
    let property = value(info, name)?;
    if let Ok(text) = property.GetString() {
        return super::normalize_address(&text.to_string());
    }
    // The Bluetooth interface address schema is a string, but tolerate a
    // provider boxing the documented numeric BluetoothAddress representation.
    let number = property.GetUInt64().ok()?;
    if number == 0 || number > 0xFFFF_FFFF_FFFF {
        return None;
    }
    Some(format!("{number:012X}"))
}
fn container(info: &DeviceInformation) -> Option<String> {
    let id = value(info, CONTAINER)?;
    if let Ok(guid) = id.GetGuid() {
        if guid == windows::core::GUID::zeroed() {
            return None;
        }
        return Some(format!("{guid:?}"));
    }
    // Some providers box properties as strings instead of GUID values.
    let text = id.GetString().ok()?.to_string();
    let guid = windows::core::GUID::try_from(text.as_str()).ok()?;
    if guid == windows::core::GUID::zeroed() {
        None
    } else {
        Some(format!("{guid:?}"))
    }
}

fn resolve(id: &str) -> Result<IAsyncOperation<DeviceInformation>> {
    DeviceInformation::CreateFromIdAsyncWithKindAndAdditionalProperties(
        &HSTRING::from(id),
        &properties(),
        DeviceInformationKind::AssociationEndpoint,
    )
}

impl Worker {
    fn error(&self, text: impl Into<String>) {
        let text = text.into();
        tracing::error!(message = %text, "Bluetooth backend error");
        let _ = self.events.send(Event::Error(text));
    }
    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        tracing::info!(message = %text, "Bluetooth backend notice");
        let _ = self.events.send(Event::Notice(text));
    }

    fn start_watchers(&mut self) {
        // A live watcher is already a scan. Restart failed watchers with a new
        // generation so callbacks from revoked registrations can't repopulate it.
        if !self.watchers.is_empty() && self.healthy.iter().all(|healthy| *healthy) {
            self.notice("Discovery is already running. Press the controller's SYNC button to make it discoverable.");
            self.publish();
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.watchers.clear();
        for (index, devices) in self.devices.iter_mut().enumerate() {
            if index == Kind::Aep.index() && !self.radios.state().allows_mutation() {
                // A failed radio-off scan must not erase already observed saved
                // pairings. Live link and HID fields are masked in publish().
                devices.retain(|_, info| {
                    info.Pairing().and_then(|pairing| pairing.IsPaired()).ok() == Some(true)
                });
            } else {
                devices.clear();
            }
        }
        self.enumerated = [false; 3];
        self.healthy = [false; 3];
        tracing::info!(
            generation = self.generation,
            "Starting Bluetooth and HID watchers"
        );
        for kind in [Kind::Aep, Kind::Bluetooth, Kind::Hid] {
            let sender = WatchSender {
                tx: self.notifications.clone(),
                generation: self.generation,
            };
            match make_watcher(kind, sender) {
                Ok(watcher) => {
                    self.watchers.push(watcher);
                    self.healthy[kind.index()] = true;
                }
                Err(error) => self.error(format!("Couldn't start {kind:?} discovery: {error}")),
            }
        }
        self.publish();
    }

    fn device_list(&self) -> Vec<Device> {
        let hid_containers: Vec<String> = self.devices[Kind::Hid.index()]
            .values()
            .filter(|info| info.IsEnabled().ok() == Some(true))
            .filter_map(container)
            .collect();
        let mut devices = Vec::new();
        for (id, info) in &self.devices[Kind::Aep.index()] {
            let Ok(name) = info.Name() else {
                continue;
            };
            let name = name.to_string();
            let Some(side) = joycon_side(&name) else {
                continue;
            };
            let paired = info
                .Pairing()
                .and_then(|pairing| pairing.IsPaired())
                .unwrap_or(false);
            // Unpaired cached endpoints that Windows explicitly says are absent
            // aren't actionable discovery results. Paired devices remain visible.
            if !paired && boolean(info, "System.Devices.Aep.IsPresent") == Some(false) {
                continue;
            }
            let direct = container(info);
            let device_address = address(info, AEP_ADDRESS);
            let bridge: Vec<String> = self.devices[Kind::Bluetooth.index()]
                .values()
                .filter(|device| {
                    let candidate = address(device, BT_ADDRESS);
                    self.healthy[Kind::Bluetooth.index()]
                        && device_address.is_some()
                        && candidate == device_address
                })
                .filter_map(container)
                .collect();
            // Never join Aep.ContainerId to a PnP ContainerId. An unambiguous
            // Bluetooth-address bridge provides the actual PnP container instead.
            let correlated = direct.or_else(|| {
                let first = bridge.first()?;
                if bridge.iter().all(|id| id == first) {
                    Some(first.clone())
                } else {
                    None
                }
            });
            let hid_enumerated =
                self.enumerated[Kind::Hid.index()] && self.healthy[Kind::Hid.index()];
            let radio_on = self.radios.state().allows_mutation();
            let hid_status = if radio_on && self.healthy[Kind::Hid.index()] {
                hid_status(correlated.as_deref(), &hid_containers, hid_enumerated)
            } else {
                super::HidStatus::Unknown
            };
            devices.push(Device {
                id: id.clone(),
                name,
                side,
                paired,
                can_pair: radio_on
                    && self.healthy[Kind::Aep.index()]
                    && info
                        .Pairing()
                        .and_then(|pairing| pairing.CanPair())
                        .unwrap_or(false),
                bluetooth_connected: if radio_on && self.healthy[Kind::Aep.index()] {
                    boolean(info, CONNECTED)
                } else {
                    None
                },
                hid_status,
            });
        }
        devices.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
        devices
    }

    fn publish(&self) {
        let _ = self.events.send(Event::Snapshot(Snapshot {
            devices: self.device_list(),
            scanning: self.healthy[Kind::Aep.index()] && !self.enumerated[Kind::Aep.index()],
            supported: true,
            adapter: self.radios.state().clone(),
            auto_repair: self.auto_repair.enabled(),
            auto_pair_any: self.auto_repair.auto_pair_any(),
            auto_repair_phase: self.auto_repair.phase().clone(),
            busy: self.pending.as_ref().map(|pending| pending.id.clone()),
            pairing_seconds_left: None,
            bluez_fast_connectable: None,
        }));
    }

    fn watch_event(&mut self, event: WatchEvent) {
        match event {
            WatchEvent::Added(kind, info) => match info.Id() {
                Ok(id) => {
                    self.devices[kind.index()].insert(id.to_string(), info);
                }
                Err(error) => self.error(format!("Discovery returned an invalid device: {error}")),
            },
            WatchEvent::Updated(kind, update) => match update.Id() {
                Ok(id) => {
                    if let Some(info) = self.devices[kind.index()].get(&id.to_string())
                        && let Err(error) = info.Update(&update)
                    {
                        self.error(format!("Device update failed: {error}"));
                    }
                }
                Err(error) => self.error(format!("Discovery returned an invalid update: {error}")),
            },
            WatchEvent::Removed(kind, id) => {
                let saved_while_off = kind == Kind::Aep
                    && !self.radios.state().allows_mutation()
                    && self.devices[kind.index()].get(&id).and_then(|info| {
                        info.Pairing().and_then(|pairing| pairing.IsPaired()).ok()
                    }) == Some(true);
                if !saved_while_off {
                    self.devices[kind.index()].remove(&id);
                }
            }
            WatchEvent::Complete(kind) => {
                self.enumerated[kind.index()] = true;
            }
            WatchEvent::Stopped(kind, aborted) => {
                self.healthy[kind.index()] = false;
                self.error(format!(
                    "{kind:?} discovery {}. Press Scan to retry discovery.",
                    if aborted { "was aborted" } else { "stopped" }
                ));
            }
            WatchEvent::Error(error) => self.error(error),
        }
    }

    fn poll_radios(&mut self, shutting_down: bool) {
        if !self.radios.poll() {
            return;
        }
        let adapter = self.radios.state().clone();
        if !shutting_down && adapter.allows_mutation() && self.wants_discovery {
            // A power cycle can leave enabled HID interfaces and cached AEP
            // link properties behind. Fresh watcher generations replace them.
            self.healthy = [false; 3];
            self.start_watchers();
        } else if !adapter.allows_mutation()
            && !matches!(adapter, AdapterState::Checking)
            && let Some(pending) = self.pending.as_mut()
            && !pending.timed_out
            && !matches!(pending.operation, Operation::Refresh(_, _))
        {
            pending.timed_out = true;
            let cancellation = cancellation_result(pending.operation.cancel());
            self.error(format!("Bluetooth radio is no longer known on. {adapter} {cancellation}; waiting for the actual operation result."));
        }
        self.publish();
    }

    fn auto_observations(&self) -> Vec<Observation> {
        self.device_list()
            .into_iter()
            .filter_map(|device| {
                let info = self.devices[Kind::Aep.index()].get(&device.id)?;
                let resolved_address =
                    address(info, AEP_ADDRESS).or_else(|| super::address_from_id(&device.id));
                Some(Observation {
                    device,
                    address: resolved_address,
                    present: boolean(info, "System.Devices.Aep.IsPresent"),
                })
            })
            .collect()
    }

    fn poll_auto_repair(&mut self) {
        let waiting = self.auto_repair.wants_sync_polling();
        let discovery_idle =
            !(self.healthy[Kind::Aep.index()] && !self.enumerated[Kind::Aep.index()]);
        if self.sync_refresh.due(
            waiting,
            self.radios.state().allows_mutation(),
            self.pending.is_some(),
            discovery_idle,
            Instant::now(),
        ) {
            tracing::info!(
                generation = self.generation,
                "Refreshing discovery for automatic Joy-Con pairing"
            );
            // Force the same generation-safe restart used for failed discovery.
            // A live but stale AEP cache must not hide a newly pairable endpoint.
            self.healthy = [false; 3];
            self.start_watchers();
        }
        if !self.auto_repair.active() {
            self.candidate_decisions.clear();
            return;
        }
        let observations = self.auto_observations();
        if waiting {
            let decisions = self.auto_repair.candidate_decisions(&observations);
            if decisions != self.candidate_decisions {
                tracing::debug!(
                    candidate_count = decisions.len(),
                    "Evaluating automatic SYNC pairing candidates"
                );
                for decision in &decisions {
                    tracing::debug!(device_id = %decision.id, can_pair = decision.can_pair,
                        resolved_address = ?decision.address, present = ?decision.present,
                        accepted = decision.accepted, reason = decision.reason,
                        "Automatic pairing candidate decision");
                }
                self.candidate_decisions = decisions;
            }
        } else {
            self.candidate_decisions.clear();
        }
        let previous = self.auto_repair.phase().clone();
        if let Some(request) = self.auto_repair.next(
            &observations,
            self.radios.state().allows_mutation(),
            self.pending.is_some(),
            Instant::now(),
        ) {
            let action = match AutoRepair::token_step(request.token) {
                AutoStep::Remove => Action::Remove,
                AutoStep::Pair => Action::Pair,
            };
            tracing::info!(action = action.label(), device_id = %request.id, "Starting opted-in automatic repair step");
            if !self.begin(request.id, action, Some(request.token)) {
                self.auto_repair.complete(request.token, false);
            }
        }
        if previous != *self.auto_repair.phase() {
            self.publish();
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Scan | Command::BeginPairingWindow(_) => {
                self.wants_discovery = true;
                self.radios.refresh();
                // Discovery is read-only and can still expose saved pairings
                // while the Bluetooth radio is off or its state is unknown.
                self.start_watchers();
            }
            Command::CancelPairingWindow => {}
            Command::SetAutoRepair(enabled) => {
                self.auto_repair.set_enabled(enabled);
                self.notice(if enabled { "Automatic unpairing enabled. A paired Joy-Con that Windows reports disconnected loses its Windows pairing immediately." } else { "Automatic unpairing disabled. Any already-started Windows operation will still finish." });
                if enabled {
                    self.wants_discovery = true;
                    if self.watchers.is_empty() {
                        self.start_watchers();
                    }
                }
                self.publish();
            }
            Command::SetAutoPairAny(enabled) => {
                self.auto_repair.set_auto_pair_any(enabled);
                self.notice(if enabled { "Automatic pairing enabled. Any unpaired Joy-Con that appears in pairing mode is paired." } else { "Automatic pairing disabled." });
                if enabled {
                    self.wants_discovery = true;
                    if self.watchers.is_empty() {
                        self.start_watchers();
                    }
                }
                self.publish();
            }
            Command::Pair(id) => {
                if self.pending.is_none() {
                    self.auto_repair.reset_cycle();
                }
                // A manual pairing should not be undone by immediate unpairing
                // before Windows reports the link it just created.
                let observations = self.auto_observations();
                self.auto_repair.protect(&id, &observations);
                self.begin(id, Action::Pair, None);
            }
            Command::Disconnect(_) => {
                let _ = self.events.send(Event::Notice(
                    "Windows does not expose a supported Classic HID disconnect API.".into(),
                ));
            }
            Command::Unpair(id) => {
                if self.pending.is_none() {
                    self.auto_repair.reset_cycle();
                }
                self.begin(id, Action::Remove, None);
            }
        }
    }

    fn begin(&mut self, id: String, action: Action, automatic: Option<AutoToken>) -> bool {
        let adapter = self.radios.preflight_state();
        if !adapter.allows_mutation() {
            self.error(format!("{} wasn't started. {adapter} Use Scan to recheck after changing Bluetooth in Windows.", action.label()));
            self.publish();
            return false;
        }
        if self.pending.is_some() {
            self.error("Another pairing or removal operation is still pending. Cancellation is not a rollback.");
            return false;
        }
        // Resolve even discovered endpoints so pairing reads current OS state and
        // explicit CLI IDs work before watcher enumeration completes.
        tracing::info!(stage = "resolve", action = action.label(), device_id = %id, elapsed_ms = 0, "Starting Bluetooth operation stage");
        match resolve(&id) {
            Ok(operation) => {
                self.pending = Some(Pending {
                    id,
                    operation: Operation::Resolve(operation, action),
                    started: Instant::now(),
                    status_error: None,
                    deadline: Instant::now() + OPERATION_TIMEOUT,
                    timed_out: false,
                    automatic,
                });
                self.publish();
                true
            }
            Err(error) => {
                self.error(format!(
                    "{} failed to resolve device: {error}",
                    action.label()
                ));
                false
            }
        }
    }

    fn start_action(
        &self,
        info: &DeviceInformation,
        action: Action,
        automatic: Option<AutoToken>,
    ) -> Result<Operation> {
        if let Some(token) = automatic {
            let id = info.Id()?.to_string();
            let observations = self.auto_observations();
            let safe = self.auto_repair.is_current(token)
                && match AutoRepair::token_step(token) {
                    AutoStep::Remove => observations
                        .iter()
                        .find(|o| o.device.id == id)
                        .is_some_and(|o| {
                            o.device.paired && super::auto_repair::disconnected(&o.device)
                        }),
                    AutoStep::Pair => {
                        for decision in self.auto_repair.candidate_decisions(&observations) {
                            tracing::debug!(stage = "preflight", device_id = %decision.id,
                                can_pair = decision.can_pair, resolved_address = ?decision.address,
                                accepted = decision.accepted, reason = decision.reason,
                                "Resolved automatic pairing candidate decision");
                        }
                        self.auto_repair
                            .pair_candidate_is_current(token, &observations, &id)
                    }
                };
            if !safe {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x80004004u32 as i32),
                    "Automatic repair preflight changed or was disabled. No mutation was started.",
                ));
            }
        }
        // Re-read held radio properties immediately before mutation. A queued
        // StateChanged event or a power change during lookup must not bypass it.
        let adapter = self.radios.preflight_state();
        if !adapter.allows_mutation() {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x80070015u32 as i32),
                format!(
                    "{} wasn't started. {adapter} Use Scan to recheck Bluetooth.",
                    action.label()
                ),
            ));
        }
        let name = info.Name()?.to_string();
        if joycon_side(&name).is_none() {
            return Err(windows::core::Error::new(
                windows::core::HRESULT(0x80070057u32 as i32),
                "The selected endpoint is not a named Joy-Con.",
            ));
        }
        let pairing = info.Pairing()?;
        let paired = pairing.IsPaired();
        let can_pair = pairing.CanPair();
        tracing::info!(
            stage = action.label(),
            device_id = %info.Id()?,
            kind = ?info.Kind()?,
            name = %name,
            is_paired = ?paired,
            can_pair = ?can_pair,
            aep_address = %diagnostic_property(info, AEP_ADDRESS, false),
            aep_present = %diagnostic_property(info, "System.Devices.Aep.IsPresent", true),
            aep_connected = %diagnostic_property(info, CONNECTED, true),
            "Resolved endpoint before Bluetooth mutation"
        );
        // Property getter failures are API failures, not pairing result statuses.
        let paired = paired?;
        let can_pair = can_pair?;
        match action {
            Action::Remove => Ok(Operation::Remove(pairing.UnpairAsync()?)),
            Action::Pair => {
                if !paired && !can_pair {
                    return Err(windows::core::Error::new(
                        windows::core::HRESULT(0x80070015u32 as i32),
                        "Windows says this endpoint can't pair now. Put the Joy-Con in SYNC mode and scan again.",
                    ));
                }
                let custom = pairing.Custom()?;
                let events = self.events.clone();
                let token = custom.PairingRequested(&TypedEventHandler::<
                    DeviceInformationCustomPairing,
                    DevicePairingRequestedEventArgs,
                >::new(move |_, args| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    match args.PairingKind() {
                        Ok(kind) if kind == DevicePairingKinds::ConfirmOnly => {
                            if let Err(error) = args.Accept() {
                                let _ = events.send(Event::Error(format!(
                                    "Couldn't accept ConfirmOnly pairing: {error}"
                                )));
                            }
                        }
                        Ok(kind) => {
                            let _ = events.send(Event::Error(format!(
                                "Unsupported pairing ceremony {kind:?}. JoyPair won't guess a PIN."
                            )));
                        }
                        Err(error) => {
                            let _ = events.send(Event::Error(format!(
                                "Couldn't read pairing ceremony: {error}"
                            )));
                        }
                    }
                    Ok(())
                }))?;
                let registration = PairingRegistration { custom, token };
                let operation = registration
                    .custom
                    .PairAsync(DevicePairingKinds::ConfirmOnly)?;
                Ok(Operation::Pair(operation, registration))
            }
        }
    }

    fn reconcile(&self, id: &str, outcome: String) -> Option<Operation> {
        tracing::info!(stage = "reconciliation", device_id = %id, elapsed_ms = 0, "Starting read-only device reconciliation");
        match resolve(id) {
            Ok(operation) => Some(Operation::Refresh(operation, outcome)),
            Err(error) => {
                self.error(format!("{outcome}. Read-only reconciliation failed to start (WinRT API): {error}. Discovery will reconcile the actual device state."));
                None
            }
        }
    }

    fn mutation_result(
        &mut self,
        id: &str,
        success: bool,
        outcome: String,
        automatic: Option<AutoToken>,
    ) -> Option<Operation> {
        if let Some(token) = automatic {
            self.auto_repair.complete(token, success);
        }
        // Publish the actual mutation outcome before starting any read-only work.
        if success {
            self.notice(outcome.clone());
        } else {
            self.error(outcome.clone());
        }
        self.reconcile(id, outcome)
    }

    fn poll_pending(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        let stage = pending.operation.stage();
        let status = pending.operation.status();
        if matches!(status, Ok(AsyncStatus::Started)) {
            if !pending.timed_out && Instant::now() >= pending.deadline {
                pending.timed_out = true;
                let cancellation = cancellation_result(pending.operation.cancel());
                tracing::warn!(stage, device_id = %pending.id, elapsed_ms = pending.started.elapsed().as_millis(), %cancellation, "Bluetooth operation stage timed out");
                let context = match &pending.operation {
                    Operation::Refresh(_, outcome) => {
                        format!("{outcome}. Read-only reconciliation timed out")
                    }
                    _ => format!(
                        "Bluetooth {stage} timed out; Windows may still finish pairing or removal"
                    ),
                };
                self.error(format!(
                    "{context}. {cancellation}; waiting for its actual terminal result."
                ));
            }
            self.pending = Some(pending);
            return;
        }
        // A failed status query is not proof that the OS operation ended. Keep
        // its handle and callback alive, cancel once, and reject new operations.
        if let Err(error) = status {
            if pending.status_error.as_deref() != Some(error.to_string().as_str()) {
                pending.status_error = Some(error.to_string());
                let cancellation = if pending.timed_out {
                    "Cancellation was already attempted; no second request was made".into()
                } else {
                    pending.timed_out = true;
                    cancellation_result(pending.operation.cancel())
                };
                tracing::error!(stage, device_id = %pending.id, elapsed_ms = pending.started.elapsed().as_millis(), %error, %cancellation, "WinRT operation status query failed");
                let context = match &pending.operation {
                    Operation::Refresh(_, outcome) => {
                        format!("{outcome}. Read-only reconciliation")
                    }
                    _ => format!("Bluetooth {stage}"),
                };
                self.error(format!("{context} status query failed (WinRT API): {error}. {cancellation}; waiting for Windows completion."));
            }
            self.pending = Some(pending);
            return;
        }
        tracing::info!(stage, device_id = %pending.id, elapsed_ms = pending.started.elapsed().as_millis(), async_status = ?status, "Bluetooth operation stage reached terminal status");
        let next = match &pending.operation {
            Operation::Resolve(operation, action) => match operation.GetResults() {
                Ok(info) => {
                    // A query result must not overwrite positive watcher evidence
                    // received while lookup was in flight, then mutate that device.
                    let watcher_veto = pending.automatic.is_some_and(|token| {
                        self.device_list()
                            .iter()
                            .find(|device| device.id == pending.id)
                            .is_some_and(|device| match AutoRepair::token_step(token) {
                                AutoStep::Remove => {
                                    device.bluetooth_connected == Some(true)
                                        || device.hid_status == super::HidStatus::Available
                                }
                                AutoStep::Pair => device.paired,
                            })
                    });
                    if watcher_veto {
                        if let Some(token) = pending.automatic {
                            self.auto_repair.complete(token, false);
                        }
                        self.notice("Automatic repair skipped: watcher evidence changed during lookup. No mutation was started.");
                        None
                    } else if pending.timed_out {
                        self.error("Device lookup ended after cancellation. No pairing or removal was started.");
                        if let Some(token) = pending.automatic {
                            self.auto_repair.complete(token, false);
                        }
                        None
                    } else {
                        self.devices[Kind::Aep.index()].insert(pending.id.clone(), info.clone());
                        match self.start_action(&info, *action, pending.automatic) {
                            Ok(operation) => Some(operation),
                            Err(error) => self.mutation_result(
                                &pending.id,
                                false,
                                format!("{} could not start: {error}", action.label()),
                                pending.automatic,
                            ),
                        }
                    }
                }
                Err(error) => {
                    self.error(format!(
                        "{} device lookup failed (WinRT API): {error}",
                        action.label()
                    ));
                    if let Some(token) = pending.automatic {
                        self.auto_repair.complete(token, false);
                    }
                    None
                }
            },
            Operation::Pair(operation, _registration) => {
                match operation.GetResults().and_then(|result| result.Status()) {
                    Ok(status) => {
                        let (success, outcome) = pair_outcome(status);
                        self.mutation_result(&pending.id, success, outcome, pending.automatic)
                    }
                    Err(error) => self.mutation_result(
                        &pending.id,
                        false,
                        format!("Pair failed (WinRT API): {error}"),
                        pending.automatic,
                    ),
                }
            }
            Operation::Remove(operation) => {
                match operation.GetResults().and_then(|result| result.Status()) {
                    Ok(status) => {
                        let (success, outcome) = remove_outcome(status);
                        self.mutation_result(&pending.id, success, outcome, pending.automatic)
                    }
                    Err(error) => self.mutation_result(
                        &pending.id,
                        false,
                        format!("Remove failed (WinRT API): {error}"),
                        pending.automatic,
                    ),
                }
            }
            Operation::Refresh(operation, outcome) => {
                match operation.GetResults() {
                    Ok(info) => {
                        self.devices[Kind::Aep.index()].insert(pending.id.clone(), info);
                    }
                    Err(error) => self.error(format!("{outcome}. Read-only reconciliation failed (WinRT API): {error}. Discovery will reconcile the actual device state.")),
                }
                None
            }
        };
        if let Some(operation) = next {
            let refresh = matches!(operation, Operation::Refresh(_, _));
            pending.operation = operation;
            pending.started = Instant::now();
            pending.status_error = None;
            // Keep the original resolve/mutation deadline. A terminal mutation
            // gets one bounded read-only refresh, never another mutation attempt.
            if refresh {
                pending.deadline = pending.started + OPERATION_TIMEOUT;
                pending.timed_out = false;
            }
            tracing::info!(stage = pending.operation.stage(), device_id = %pending.id, elapsed_ms = 0, "Bluetooth operation stage started");
            self.pending = Some(pending);
        }
        self.publish();
    }
}

/// Apartment cleanup runs only after watchers and callbacks have been revoked.
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            RoUninitialize();
        }
    }
}

pub(super) fn run(commands: Receiver<Command>, events: Sender<Event>, auto_scan: bool) {
    // This is a dedicated MTA thread. No GUI apartment or message loop is touched.
    if let Err(error) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
        let _ = events.send(Event::Error(format!(
            "Couldn't initialize Windows Runtime: {error}"
        )));
        return;
    }
    let _apartment = Apartment;
    let (notifications, received) = mpsc::channel();
    let mut worker = Worker {
        events,
        notifications,
        generation: 0,
        watchers: Vec::new(),
        devices: std::array::from_fn(|_| BTreeMap::new()),
        enumerated: [false; 3],
        healthy: [false; 3],
        radios: RadioMonitor::new(),
        wants_discovery: auto_scan,
        auto_repair: AutoRepair::new(),
        sync_refresh: SyncRefresh::new(),
        candidate_decisions: Vec::new(),
        pending: None,
    };
    worker.radios.refresh();
    if auto_scan {
        worker.start_watchers();
    } else {
        worker.publish();
    }
    let mut shutting_down = false;
    loop {
        worker.poll_radios(shutting_down);
        if !shutting_down {
            match commands.try_recv() {
                Ok(command) => worker.command(command),
                Err(TryRecvError::Disconnected) => {
                    shutting_down = true;
                    worker.watchers.clear();
                    worker.radios.shutdown();
                    if let Some(pending) = worker.pending.as_mut() {
                        let cancellation = cancellation_result(pending.operation.cancel());
                        tracing::info!(stage = pending.operation.stage(), device_id = %pending.id, elapsed_ms = pending.started.elapsed().as_millis(), %cancellation, "Bluetooth worker shutdown cancellation");
                        if cancellation.starts_with("Cancellation request failed") {
                            let _ = worker.events.send(Event::Error(cancellation));
                        }
                        pending.timed_out = true;
                    }
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        worker.poll_pending();
        if !shutting_down {
            worker.poll_auto_repair();
        }
        if shutting_down && worker.pending.is_none() && !worker.radios.has_pending_query() {
            break;
        }
        // recv_timeout is only a worker scheduling interval, not an operation
        // timeout. Watcher callbacks wake it immediately when evidence changes.
        if let Ok((generation, event)) = received.recv_timeout(Duration::from_millis(40)) {
            if generation == worker.generation {
                worker.watch_event(event);
            }
            for (generation, event) in received.try_iter().take(255) {
                if generation == worker.generation {
                    worker.watch_event(event);
                }
            }
            worker.publish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_remove_is_a_result_status_not_an_hresult() {
        let (success, message) = remove_outcome(DeviceUnpairingResultStatus::Failed);
        assert!(!success);
        assert_eq!(
            message,
            "Remove failed: Failed (4). Unknown failure; Windows provided no further detail."
        );
        assert!(!message.contains("0x80004005"));
        assert!(!message.contains("AccessDenied"));
    }

    #[test]
    fn failed_pair_and_unknown_statuses_preserve_numeric_results() {
        for status in [
            DevicePairingResultStatus::Failed,
            DevicePairingResultStatus(123),
        ] {
            let (success, message) = pair_outcome(status);
            assert!(!success);
            assert!(message.contains(&pair_result(status)));
            assert!(message.contains("Windows provided no further detail"));
            assert!(!message.contains("0x80004005"));
        }
        let (success, message) = remove_outcome(DeviceUnpairingResultStatus(123));
        assert!(!success);
        assert!(message.contains("Unknown (123)"));
    }

    #[test]
    fn successful_and_known_failed_results_remain_distinct() {
        for status in [
            DevicePairingResultStatus::Paired,
            DevicePairingResultStatus::AlreadyPaired,
        ] {
            let (success, message) = pair_outcome(status);
            assert!(success);
            assert!(message.starts_with("Pair completed:"));
        }
        for status in [
            DeviceUnpairingResultStatus::Unpaired,
            DeviceUnpairingResultStatus::AlreadyUnpaired,
        ] {
            let (success, message) = remove_outcome(status);
            assert!(success);
            assert!(message.starts_with("Remove completed:"));
        }
        let (success, message) = remove_outcome(DeviceUnpairingResultStatus::AccessDenied);
        assert!(!success);
        assert_eq!(message, "Remove failed: AccessDenied (3)");
    }
}
