//! Background worker service for Direct HCI, mirroring `crate::input::InputService`
//! so the GPUI desktop window can manage Direct HCI adapters, pairing mode,
//! live Joy-Con input, and ViGEmBus virtual gamepad output without blocking the UI.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};

use crate::input::{
    Buttons, ControllerInput, ControllerKind, GamepadOutput, InputSettings, Link, Stick,
    RumbleMotors, VirtualGamepadSink, apply_parsed_report, encode_hd_rumble,
};

use super::{
    AdapterInfo, BdAddr, DirectHciEvent, HciTransport, firmware, hci::HciHost, list_adapters,
    open_transport, power,
};

const MAX_LOG_LINES: usize = 32;
// Full input reports normally arrive around 60 Hz. Allow short radio gaps
// while releasing stale controls sooner than the Bluetooth link timeout.
const INPUT_REPORT_TIMEOUT: Duration = Duration::from_millis(250);
// After 250 ms more of silence (500 ms total without a report), send a single
// `0x03 0x30` nudge in case the controller paused continuous reporting.
const SILENT_NUDGE_DELAY: Duration = Duration::from_millis(250);
// If a controller stays silent for 1.5 s past stale-input release (~1.75 s
// total), its link is wedged. Proactively disconnect so the Joy-Con can
// re-page immediately instead of hanging for Bluetooth's 30 s LMP timeout.
const DEAD_LINK_TIMEOUT: Duration = Duration::from_millis(1500);
// Crisp Nintendo Switch-style tactile tick (320 Hz LRA pulse) on connect/reconnect.
const CONNECT_TICK_RUMBLE: RumbleMotors = RumbleMotors {
    large: 0,
    small: 120,
};
const CONNECT_TICK_DURATION: Duration = Duration::from_millis(75);
const RUMBLE_RETRY_DELAY: Duration = Duration::from_millis(500);
// Brief pause after OS wake so USB hubs / btusb finish port reset before we
// reopen the adapter and re-upload volatile RAM firmware (e.g. Realtek).
const RESUME_REOPEN_INITIAL_DELAY: Duration = Duration::from_millis(800);
const RESUME_REOPEN_RETRY_DELAY: Duration = Duration::from_millis(1500);
const RESUME_REOPEN_MAX_ATTEMPTS: u8 = 5;
const RESUME_RECOVERY_COOLDOWN: Duration = Duration::from_secs(5);

fn release_stale_inputs(
    last_reports: &mut HashMap<BdAddr, Instant>,
    live: &mut BTreeMap<BdAddr, ControllerInput>,
    now: Instant,
    logs: &mut Vec<String>,
) -> bool {
    let mut released = false;
    last_reports.retain(|addr, last_report| {
        if now.duration_since(*last_report) < INPUT_REPORT_TIMEOUT {
            return true;
        }
        if let Some(input) = live.get_mut(addr) {
            input.buttons = Buttons::default();
            input.left_stick = Stick::default();
            input.right_stick = Stick::default();
            input.imu = None;
            logs.push(format!(
                "Released {} ({addr}) input after {} ms without a report.",
                input.kind.label(),
                INPUT_REPORT_TIMEOUT.as_millis(),
            ));
            released = true;
        }
        false
    });
    released
}

/// Summary of a controller stored in the active adapter's DPAPI/`0600` `KeyStore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedSummary {
    pub addr: BdAddr,
    pub kind: Option<ControllerKind>,
    pub connected: bool,
    pub last_reconnect_ms: Option<u32>,
}

/// Immutable snapshot polled by the GPUI window on its 50 ms refresh tick.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectHciSnapshot {
    pub supported: bool,
    pub auto_run: bool,
    pub probed: bool,
    pub running: bool,
    pub ready: bool,
    pub driver_busy: bool,
    pub needs_relaunch: bool,
    pub pairing_mode: bool,
    pub pairing_seconds_left: Option<u32>,
    pub adapters: Vec<AdapterInfo>,
    pub selected_adapter: Option<AdapterInfo>,
    pub local_addr: Option<BdAddr>,
    pub firmware_status: Option<String>,
    pub paired_controllers: Vec<PairedSummary>,
    #[cfg(target_os = "linux")]
    pub bonds_to_repair: usize,
    pub controllers: Vec<ControllerInput>,
    pub reconnect_ms_by_key: BTreeMap<String, u32>,
    pub virtual_gamepad: bool,
    pub virtual_gamepad_kind: crate::config::VirtualGamepadKind,
    pub dsu_server: bool,
    pub dsu_status: Option<String>,
    pub merge_joycons: bool,
    pub swap_ab_xy: bool,
    pub driver_available: bool,
    pub outputs: Vec<GamepadOutput>,
    pub logs: Vec<String>,
    pub error: Option<String>,
    pub notice: Option<String>,
}

impl DirectHciSnapshot {
    pub fn initial(settings: InputSettings) -> Self {
        Self {
            supported: cfg!(any(windows, target_os = "linux")),
            auto_run: false,
            probed: false,
            running: false,
            ready: false,
            driver_busy: false,
            needs_relaunch: false,
            pairing_mode: false,
            pairing_seconds_left: None,
            adapters: Vec::new(),
            selected_adapter: None,
            local_addr: None,
            firmware_status: None,
            paired_controllers: Vec::new(),
            #[cfg(target_os = "linux")]
            bonds_to_repair: 0,
            controllers: Vec::new(),
            reconnect_ms_by_key: BTreeMap::new(),
            virtual_gamepad: settings.virtual_gamepad,
            virtual_gamepad_kind: settings.virtual_gamepad_kind,
            dsu_server: settings.dsu_server,
            dsu_status: None,
            merge_joycons: settings.merge_joycons,
            swap_ab_xy: settings.swap_ab_xy,
            driver_available: false,
            outputs: Vec::new(),
            logs: Vec::new(),
            error: None,
            notice: None,
        }
    }
}

/// Commands sent from the GPUI thread to the Direct HCI background thread.
#[derive(Clone, Debug)]
pub enum DirectHciCommand {
    RefreshAdapters,
    SetAutoRun {
        enabled: bool,
        adapter_id: Option<String>,
        sleep_on_stop: bool,
    },
    Start {
        adapter_id: Option<String>,
        pairing_mode: bool,
    },
    Stop {
        sleep_controllers: bool,
    },
    SetPairingMode(bool),
    BeginPairingWindow {
        duration_secs: u64,
    },
    CancelPairingWindow,
    SleepAll,
    ForgetController(BdAddr),
    #[cfg(target_os = "linux")]
    RemoveBondAfterBluezPairing(BdAddr),
    SetInputSettings(InputSettings),
    BindWinUsb {
        instance_id: String,
    },
    RestoreWindowsBluetooth {
        instance_id: String,
    },
    SetupLinuxVirtualDevices,
    DismissError,
}

#[derive(Clone)]
pub struct DirectHciService {
    shared: Arc<Mutex<DirectHciSnapshot>>,
    commands: Sender<DirectHciCommand>,
}

impl DirectHciService {
    pub fn start(settings: InputSettings) -> Self {
        Self::start_inner(
            settings,
            #[cfg(target_os = "linux")]
            None,
        )
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn start_with_bluez(
        settings: InputSettings,
        bluez: Sender<crate::bluetooth::Command>,
    ) -> Self {
        Self::start_inner(settings, Some(bluez))
    }

    fn start_inner(
        settings: InputSettings,
        #[cfg(target_os = "linux")] bluez: Option<Sender<crate::bluetooth::Command>>,
    ) -> Self {
        let snapshot = Arc::new(Mutex::new(DirectHciSnapshot::initial(settings)));
        let (commands, command_rx) = mpsc::channel();
        let shared = snapshot.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("joypair-direct-hci".into())
            .spawn(move || {
                run_worker(
                    shared,
                    command_rx,
                    settings,
                    #[cfg(target_os = "linux")]
                    bluez,
                )
            })
            && let Ok(mut guard) = snapshot.lock()
        {
            guard.error = Some(format!("Couldn't start Direct HCI worker: {error}"));
        }
        Self {
            shared: snapshot,
            commands,
        }
    }

    pub fn snapshot(&self) -> DirectHciSnapshot {
        self.shared
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| DirectHciSnapshot::initial(InputSettings::default()))
    }

    pub fn send(&self, command: DirectHciCommand) {
        let _ = self.commands.send(command);
    }

    pub fn refresh_adapters(&self) {
        self.send(DirectHciCommand::RefreshAdapters);
    }

    pub fn set_auto_run(&self, enabled: bool, adapter_id: Option<String>, sleep_on_stop: bool) {
        self.send(DirectHciCommand::SetAutoRun {
            enabled,
            adapter_id,
            sleep_on_stop,
        });
    }

    pub fn start_host(&self, adapter_id: Option<String>, pairing_mode: bool) {
        self.send(DirectHciCommand::Start {
            adapter_id,
            pairing_mode,
        });
    }

    pub fn stop_host(&self, sleep_controllers: bool) {
        self.send(DirectHciCommand::Stop { sleep_controllers });
    }

    pub fn set_pairing_mode(&self, enabled: bool) {
        self.send(DirectHciCommand::SetPairingMode(enabled));
    }

    pub fn begin_pairing_window(&self, duration_secs: u64) {
        self.send(DirectHciCommand::BeginPairingWindow { duration_secs });
    }

    pub fn cancel_pairing_window(&self) {
        self.send(DirectHciCommand::CancelPairingWindow);
    }

    pub fn sleep_all(&self) {
        self.send(DirectHciCommand::SleepAll);
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn remove_bond_after_bluez_pairing(&self, addr: BdAddr) {
        self.send(DirectHciCommand::RemoveBondAfterBluezPairing(addr));
    }

    pub fn forget_controller(&self, addr: BdAddr) {
        self.send(DirectHciCommand::ForgetController(addr));
    }

    pub fn update_input_settings(&self, settings: InputSettings) {
        self.send(DirectHciCommand::SetInputSettings(settings));
    }

    pub fn dismiss_error(&self) {
        self.send(DirectHciCommand::DismissError);
    }

    pub fn bind_winusb(&self, instance_id: String) {
        self.send(DirectHciCommand::BindWinUsb { instance_id });
    }

    pub fn restore_windows_bluetooth(&self, instance_id: String) {
        self.send(DirectHciCommand::RestoreWindowsBluetooth { instance_id });
    }

    pub fn setup_linux_virtual_devices(&self) {
        self.send(DirectHciCommand::SetupLinuxVirtualDevices);
    }
}

struct ActiveSession {
    transport: Box<dyn HciTransport>,
    host: HciHost,
    adapter: AdapterInfo,
    firmware_status: String,
    pairing_mode: bool,
    pairing_deadline: Option<Instant>,
    live: BTreeMap<BdAddr, ControllerInput>,
    last_reports: HashMap<BdAddr, Instant>,
    /// Tracks when a controller first went silent after releasing stale input
    /// so we can nudge at `SILENT_NUDGE_DELAY` and disconnect at `DEAD_LINK_TIMEOUT`.
    silent_since: HashMap<BdAddr, Instant>,
    /// Controllers already sent a `0x03 0x30` nudge during the current silence window.
    nudged_silent: HashSet<BdAddr>,
    /// Deadlines to turn off the brief Switch-style connect/reconnect haptic tick.
    connect_tick_off_at: HashMap<BdAddr, Instant>,
    /// Timestamp of the most recent dead-link disconnect; if two controllers
    /// go dead within 1.5 s of each other, the adapter baseband itself hung and
    /// needs an `HCI_Reset` to restore Page Scan.
    last_dead_link_at: Option<Instant>,
    pending_rumble: BTreeMap<BdAddr, RumbleMotors>,
    rumble_retry_at: Instant,
    reconnect_ms: HashMap<BdAddr, u32>,
    #[cfg(target_os = "linux")]
    new_bonds: std::collections::HashSet<BdAddr>,
    #[cfg(target_os = "linux")]
    hid_connections: std::collections::HashSet<BdAddr>,
}

impl ActiveSession {
    fn sync_rumble(&mut self, updates: Vec<(String, RumbleMotors)>) {
        for (key, motors) in updates {
            if let Some(addr) = key.strip_prefix("direct-hci:").and_then(BdAddr::parse)
                && self.live.contains_key(&addr)
            {
                self.pending_rumble.insert(addr, motors);
            }
        }
        if Instant::now() < self.rumble_retry_at {
            return;
        }
        // Rumble shares the adapter's ACL output pipe. Keep only the newest
        // motor state for each controller, and prioritize input during stalls.
        let candidates: Vec<(BdAddr, RumbleMotors)> = self
            .pending_rumble
            .iter()
            .filter(|(addr, _)| {
                self.last_reports
                    .get(addr)
                    .is_some_and(|last_report| last_report.elapsed() < INPUT_REPORT_TIMEOUT)
            })
            .map(|(&addr, &motors)| (addr, motors))
            .collect();
        for (addr, motors) in candidates {
            tracing::debug!(
                addr = %addr,
                large = motors.large,
                small = motors.small,
                "Sending Direct HCI rumble"
            );
            match self.host.send_rumble(
                self.transport.as_mut(),
                addr,
                encode_hd_rumble(motors),
            ) {
                Ok(true) => {
                    self.pending_rumble.remove(&addr);
                }
                Ok(false) => {
                    // Adapter ACL TX buffer is busy; keep latest rumble queued
                    // until EVT_NUMBER_OF_COMPLETED_PACKETS frees a slot.
                    break;
                }
                Err(err) => {
                    self.rumble_retry_at = Instant::now() + RUMBLE_RETRY_DELAY;
                    tracing::warn!(addr = %addr, error = %err, "Direct HCI rumble send failed");
                    break;
                }
            }
        }
    }
}

struct ResumeReopen {
    adapter_id: String,
    next_attempt: Instant,
    attempts_left: u8,
}

struct WorkerState {
    settings: InputSettings,
    adapters: Vec<AdapterInfo>,
    virtual_pads: VirtualGamepadSink,
    logs: VecDeque<String>,
    error: Option<String>,
    dismissed_pad_error: Option<String>,
    notice: Option<String>,
    driver_busy: bool,
    needs_relaunch: bool,
    auto_run: bool,
    probed: bool,
    preferred_adapter_id: Option<String>,
    next_auto_probe: Instant,
    resume_reopen: Option<ResumeReopen>,
    last_resume_recovery: Option<Instant>,
    active: Option<ActiveSession>,
    #[cfg(target_os = "linux")]
    bonds_to_repair: std::collections::HashSet<BdAddr>,
}

impl WorkerState {
    fn new(settings: InputSettings) -> Self {
        let mut state = Self {
            settings,
            adapters: Vec::new(),
            virtual_pads: VirtualGamepadSink::new(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            error: None,
            dismissed_pad_error: None,
            notice: None,
            driver_busy: false,
            needs_relaunch: false,
            auto_run: false,
            probed: false,
            preferred_adapter_id: None,
            next_auto_probe: Instant::now(),
            resume_reopen: None,
            last_resume_recovery: None,
            active: None,
            #[cfg(target_os = "linux")]
            bonds_to_repair: Default::default(),
        };
        state.refresh_adapters();
        state
    }

    fn push_log(&mut self, line: impl Into<String>) {
        let line = line.into();
        tracing::info!(target: "joypair::direct_hci", "{line}");
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    fn refresh_adapters(&mut self) {
        match list_adapters() {
            Ok(mut adapters) => {
                // While we own an active WinUSB handle, re-probing that same
                // device returns Access Denied because WinUSB handles are
                // exclusive. Keep the active adapter's healthy metadata intact.
                if let Some(session) = &self.active {
                    let mut matched = false;
                    for adapter in &mut adapters {
                        let same_inst = adapter.instance_id.is_some()
                            && adapter.instance_id == session.adapter.instance_id;
                        if same_inst || adapter.id.eq_ignore_ascii_case(&session.adapter.id) {
                            *adapter = session.adapter.clone();
                            adapter.direct_ready = true;
                            adapter.driver_hint = if cfg!(target_os = "linux") {
                                "Linux HCI_CHANNEL_USER (Direct HCI active)".into()
                            } else {
                                "WinUSB (Direct HCI active)".into()
                            };
                            matched = true;
                            break;
                        }
                    }
                    if !matched {
                        let mut active_info = session.adapter.clone();
                        active_info.direct_ready = true;
                        active_info.driver_hint = if cfg!(target_os = "linux") {
                            "Linux HCI_CHANNEL_USER (Direct HCI active)".into()
                        } else {
                            "WinUSB (Direct HCI active)".into()
                        };
                        adapters.insert(0, active_info);
                    }
                }
                self.adapters = adapters;
            }
            Err(error) => {
                self.error = Some(error);
            }
        }
    }

    fn start_session(&mut self, adapter_id: Option<String>, pairing_mode: bool) {
        self.stop_session(false);
        self.error = None;
        self.dismissed_pad_error = None;
        self.notice = None;
        self.refresh_adapters();

        let (mut transport, adapter) = match open_transport(adapter_id.as_deref()) {
            Ok(pair) => pair,
            Err(error) => {
                self.error = Some(error);
                return;
            }
        };

        self.push_log(format!(
            "Opened {} ({:04X}:{:04X}) via {}",
            adapter.label, adapter.vid, adapter.pid, adapter.driver_hint
        ));

        let fw_status = match firmware::ensure_adapter_firmware(&mut *transport, &adapter, &[]) {
            Ok(text) => {
                self.push_log(format!("Firmware: {text}"));
                text
            }
            Err(error) => {
                let msg = format!("Firmware initialization failed: {error}");
                self.push_log(msg.clone());
                self.error = Some(msg);
                return;
            }
        };

        let mut host = HciHost::new(pairing_mode);
        let _ = host.set_merge_joycons(&mut *transport, self.settings.merge_joycons);
        if let Err(error) = host.start(&mut *transport) {
            self.error = Some(format!("HCI_Reset failed: {error}"));
            return;
        }

        self.notice = Some(format!("Starting Direct HCI on {}...", adapter.label));
        self.active = Some(ActiveSession {
            transport,
            host,
            adapter,
            firmware_status: fw_status,
            pairing_mode,
            pairing_deadline: None,
            live: BTreeMap::new(),
            last_reports: HashMap::new(),
            silent_since: HashMap::new(),
            nudged_silent: HashSet::new(),
            connect_tick_off_at: HashMap::new(),
            last_dead_link_at: None,
            pending_rumble: BTreeMap::new(),
            rumble_retry_at: Instant::now(),
            reconnect_ms: HashMap::new(),
            #[cfg(target_os = "linux")]
            new_bonds: Default::default(),
            #[cfg(target_os = "linux")]
            hid_connections: Default::default(),
        });
        // Update cached adapter list immediately so Settings reflects the active
        // Direct HCI state ("Instant Wake ready" + Restore button) without waiting.
        self.refresh_adapters();
    }

    fn stop_session(&mut self, sleep_controllers: bool) {
        if let Some(mut session) = self.active.take() {
            if sleep_controllers && !session.live.is_empty() {
                match session.host.sleep_all(&mut *session.transport) {
                    Ok(count) if count > 0 => {
                        self.push_log(format!(
                            "Sent sleep (0x06 0x00) to {count} controller(s) before stopping."
                        ));
                        let deadline = Instant::now() + Duration::from_millis(450);
                        while Instant::now() < deadline {
                            if session.host.step(&mut *session.transport, 20).is_err() {
                                break;
                            }
                            let mut disconnected_any = false;
                            let events: Vec<_> = session.host.drain_events().collect();
                            for ev in events {
                                if let DirectHciEvent::ControllerDisconnected { addr, .. } = ev {
                                    session.live.remove(&addr);
                                    disconnected_any = true;
                                }
                            }
                            if disconnected_any && session.live.is_empty() {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        self.push_log(format!("Sleep before stop failed: {error}"));
                    }
                }
            }
            self.push_log(format!("Stopped Direct HCI on {}.", session.adapter.label));
            self.notice = Some("Direct HCI stopped.".into());
        }
        let inactive = InputSettings {
            dsu_server: false,
            ..self.settings
        };
        self.virtual_pads.sync(false, &inactive, &[]);
    }

    fn sync_virtual_pads(&mut self) {
        let controllers: Vec<ControllerInput> = self
            .active
            .as_ref()
            .map(|session| session.live.values().cloned().collect())
            .unwrap_or_default();
        let active = self.active.is_some();
        let enable = active && self.settings.virtual_gamepad;
        let effective = InputSettings {
            dsu_server: active && self.settings.dsu_server,
            ..self.settings
        };
        self.virtual_pads.sync(enable, &effective, &controllers);
        let rumble_updates = self.virtual_pads.take_rumble_updates();
        if let Some(session) = self.active.as_mut() {
            session.sync_rumble(rumble_updates);
        }
        let raw_outputs = self.virtual_pads.take_raw_hid_outputs();
        if !raw_outputs.is_empty()
            && let Some(session) = self.active.as_mut()
        {
            for (key, report) in raw_outputs {
                if let Some(addr_str) = key.strip_prefix("direct-hci:")
                    && let Some(addr) = BdAddr::parse(addr_str)
                    && let Err(err) =
                        session
                            .host
                            .send_raw_hid_output(session.transport.as_mut(), addr, &report)
                {
                    tracing::warn!(addr = %addr, error = %err, "Direct HCI raw HID output failed");
                }
            }
        }
    }

    fn handle_command(&mut self, cmd: DirectHciCommand) {
        match cmd {
            DirectHciCommand::RefreshAdapters => {
                self.error = None;
                self.refresh_adapters();
            }
            DirectHciCommand::SetAutoRun {
                enabled,
                adapter_id,
                sleep_on_stop,
            } => {
                self.auto_run = enabled;
                self.preferred_adapter_id = adapter_id;
                if enabled {
                    self.next_auto_probe = Instant::now();
                    self.try_auto_start();
                } else {
                    self.resume_reopen = None;
                    self.stop_session(sleep_on_stop);
                }
                self.probed = true;
            }
            DirectHciCommand::Start {
                adapter_id,
                pairing_mode,
            } => {
                self.resume_reopen = None;
                self.start_session(adapter_id, pairing_mode);
            }
            DirectHciCommand::Stop { sleep_controllers } => {
                self.auto_run = false;
                self.resume_reopen = None;
                self.stop_session(sleep_controllers);
            }
            DirectHciCommand::SetPairingMode(enabled) => {
                if let Some(session) = self.active.as_mut() {
                    match session
                        .host
                        .set_pairing_mode(&mut *session.transport, enabled)
                    {
                        Ok(()) => {
                            session.pairing_mode = enabled;
                            if !enabled {
                                session.pairing_deadline = None;
                            }
                            self.notice = Some(if enabled {
                                "Pairing mode on: hold SYNC on a Joy-Con to pair.".into()
                            } else {
                                "Passive wake mode: press any button on a paired Joy-Con.".into()
                            });
                        }
                        Err(error) => {
                            self.error = Some(format!("Couldn't change pairing mode: {error}"));
                        }
                    }
                }
            }
            DirectHciCommand::BeginPairingWindow { duration_secs } => {
                if self.active.is_none() && self.auto_run {
                    self.try_auto_start();
                }
                if let Some(session) = self.active.as_mut() {
                    match session.host.set_pairing_mode(&mut *session.transport, true) {
                        Ok(()) => {
                            session.pairing_mode = true;
                            session.pairing_deadline =
                                Some(Instant::now() + Duration::from_secs(duration_secs.max(10)));
                            self.notice = Some(
                                "Hold the small SYNC button on your Joy-Con's rail until the lights cycle."
                                    .into(),
                            );
                        }
                        Err(error) => {
                            self.error = Some(format!("Couldn't start pairing: {error}"));
                        }
                    }
                }
            }
            DirectHciCommand::CancelPairingWindow => {
                if let Some(session) = self.active.as_mut() {
                    session.pairing_deadline = None;
                    if session.pairing_mode {
                        match session
                            .host
                            .set_pairing_mode(&mut *session.transport, false)
                        {
                            Ok(()) => {
                                session.pairing_mode = false;
                                self.notice = Some(
                                    "Ready — press any normal button on a paired Joy-Con to wake."
                                        .into(),
                                );
                            }
                            Err(error) => {
                                self.error = Some(format!("Couldn't stop pairing: {error}"));
                            }
                        }
                    }
                }
            }
            DirectHciCommand::SleepAll => {
                if let Some(session) = self.active.as_mut() {
                    match session.host.sleep_all(&mut *session.transport) {
                        Ok(0) => {
                            self.notice = Some("No connected Joy-Cons to put to sleep.".into());
                        }
                        Ok(count) => {
                            self.notice = Some(format!(
                                "Sent sleep (0x06 0x00) to {count} controller(s). Press any button to wake."
                            ));
                        }
                        Err(error) => {
                            self.error = Some(format!("Couldn't sleep controllers: {error}"));
                        }
                    }
                }
            }
            DirectHciCommand::ForgetController(addr) => {
                if let Some(session) = self.active.as_mut() {
                    match session.host.forget_controller(addr) {
                        Ok(true) => {
                            session.reconnect_ms.remove(&addr);
                            self.notice = Some(format!("Forgot stored link key for {addr}."));
                        }
                        Ok(false) => {}
                        Err(error) => {
                            self.error = Some(format!("Couldn't forget {addr}: {error}"));
                        }
                    }
                }
            }
            #[cfg(target_os = "linux")]
            DirectHciCommand::RemoveBondAfterBluezPairing(addr) => {
                self.remove_bond_after_bluez_pairing(addr);
            }
            DirectHciCommand::SetInputSettings(settings) => {
                self.settings = settings;
                self.dismissed_pad_error = None;
                if let Some(session) = self.active.as_mut() {
                    let _ = session
                        .host
                        .set_merge_joycons(&mut *session.transport, settings.merge_joycons);
                }
                self.sync_virtual_pads();
            }
            DirectHciCommand::BindWinUsb { instance_id } => {
                self.run_windows_driver_op(true, &instance_id);
            }
            DirectHciCommand::RestoreWindowsBluetooth { instance_id } => {
                self.run_windows_driver_op(false, &instance_id);
            }
            DirectHciCommand::SetupLinuxVirtualDevices => {
                self.run_linux_udev_setup();
            }
            DirectHciCommand::DismissError => {
                self.error = None;
                self.dismissed_pad_error = self.virtual_pads.error();
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn remove_bond_after_bluez_pairing(&mut self, addr: BdAddr) {
        use super::store::KeyStore;

        let mut removed = false;
        let mut failures = Vec::new();
        let active_path = self.active.as_mut().and_then(|session| {
            let adapter = session.host.local_addr()?;
            match session.host.forget_controller(addr) {
                Ok(changed) => removed = changed,
                Err(error) => failures.push(error),
            }
            Some(KeyStore::path_for_adapter(adapter))
        });
        match KeyStore::adapter_store_paths() {
            Ok(paths) => {
                for path in paths {
                    if Some(&path) == active_path.as_ref() {
                        continue;
                    }
                    match KeyStore::load_from(&path).and_then(|mut store| store.remove(addr)) {
                        Ok(changed) => removed |= changed,
                        Err(error) => failures.push(error),
                    }
                }
            }
            Err(error) => failures.push(error),
        }
        if removed {
            self.bonds_to_repair.insert(addr);
            self.push_log(format!("Removed older Instant Wake pairing for {addr} after BlueZ pairing."));
        }
        if !failures.is_empty() {
            self.error = Some(format!(
                "Paired in BlueZ, but couldn't remove the old Instant Wake pairing: {}",
                failures.join(" ")
            ));
        }
    }

    fn run_windows_driver_op(&mut self, bind_winusb: bool, instance_id: &str) {
        self.resume_reopen = None;
        self.stop_session(true);
        self.error = None;
        #[cfg(windows)]
        {
            use super::driver_winusb::{DriverOp, run_driver_op};
            let op = if bind_winusb {
                DriverOp::BindWinUsb
            } else {
                DriverOp::RestoreWindowsBluetooth
            };
            self.push_log(if bind_winusb {
                format!("Binding {instance_id} to inbox WinUSB.sys...")
            } else {
                format!("Restoring Windows Bluetooth driver on {instance_id}...")
            });
            match run_driver_op(op, instance_id) {
                Ok(result) => {
                    self.push_log(result.message.clone());
                    self.notice = Some(result.message);
                    // Wait briefly for Windows PnP to finish cycling the USB interface.
                    std::thread::sleep(Duration::from_millis(600));
                    self.refresh_adapters();
                    if bind_winusb && self.auto_run {
                        self.next_auto_probe = Instant::now();
                        self.try_auto_start();
                    }
                }
                Err(error) => {
                    self.push_log(format!("Driver switch failed: {error}"));
                    self.error = Some(error);
                    self.refresh_adapters();
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            if bind_winusb {
                self.push_log(format!("Preparing {instance_id} for Direct HCI..."));
                match super::transport_linux::run_linux_setup(instance_id) {
                    Ok(result) => {
                        self.push_log(result.message.clone());
                        if result.needs_relaunch {
                            self.notice = Some(format!(
                                "{} Restarting JoyPair to activate Direct HCI permissions...",
                                result.message
                            ));
                            self.needs_relaunch = true;
                        } else {
                            self.notice = Some(result.message);
                            std::thread::sleep(Duration::from_millis(300));
                            self.refresh_adapters();
                            if self.auto_run {
                                self.next_auto_probe = Instant::now();
                                self.try_auto_start();
                            }
                        }
                    }
                    Err(error) => {
                        self.push_log(format!("Direct HCI setup failed: {error}"));
                        self.error = Some(error);
                        self.refresh_adapters();
                    }
                }
            } else {
                self.preferred_adapter_id = None;
                self.push_log(format!("Restoring {instance_id} to BlueZ (power on)..."));
                match super::transport_linux::run_linux_restore(instance_id) {
                    Ok(msg) => {
                        self.push_log(msg.clone());
                        self.notice = Some(msg);
                        std::thread::sleep(Duration::from_millis(300));
                        self.refresh_adapters();
                    }
                    Err(error) => {
                        self.push_log(format!("Restore BlueZ failed: {error}"));
                        self.error = Some(error);
                        self.refresh_adapters();
                    }
                }
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (bind_winusb, instance_id);
            self.error = Some("Adapter driver switching is supported on Windows and Linux.".into());
        }
    }

    fn run_linux_udev_setup(&mut self) {
        self.error = None;
        #[cfg(target_os = "linux")]
        {
            self.push_log("Setting up /dev/uhid & /dev/uinput access (Polkit)...");
            match super::transport_linux::run_linux_udev_setup() {
                Ok(msg) => {
                    self.push_log(msg.clone());
                    self.notice = Some(msg);
                    self.sync_virtual_pads();
                }
                Err(error) => {
                    self.push_log(format!("Virtual controller permission setup failed: {error}"));
                    self.error = Some(error);
                }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.error = Some("udev setup is Linux-only.".into());
        }
    }

    fn handle_system_resume(&mut self, reason: &str) -> bool {
        if self.driver_busy {
            return false;
        }
        let now = Instant::now();
        if self
            .last_resume_recovery
            .is_some_and(|prev| now.saturating_duration_since(prev) < RESUME_RECOVERY_COOLDOWN)
        {
            return false;
        }
        let Some(session) = self.active.as_ref() else {
            return false;
        };
        let adapter_id = session.adapter.id.clone();
        let label = session.adapter.label.clone();
        self.push_log(format!(
            "System resumed from sleep ({reason}); reinitializing Direct HCI on {label}..."
        ));
        self.stop_session(false);
        self.error = None;
        self.notice = Some(format!(
            "System resumed from sleep. Reinitializing {label}..."
        ));
        self.resume_reopen = Some(ResumeReopen {
            adapter_id,
            next_attempt: now + RESUME_REOPEN_INITIAL_DELAY,
            attempts_left: RESUME_REOPEN_MAX_ATTEMPTS,
        });
        self.last_resume_recovery = Some(now);
        true
    }

    fn try_resume_reopen(&mut self) -> bool {
        if self.active.is_some() || self.driver_busy {
            self.resume_reopen = None;
            return false;
        }
        let Some(pending) = self.resume_reopen.as_ref() else {
            return false;
        };
        if Instant::now() < pending.next_attempt {
            return false;
        }
        let pending = self.resume_reopen.take().unwrap();
        self.start_session(Some(pending.adapter_id.clone()), false);
        if self.active.is_none() {
            if pending.attempts_left > 1 {
                self.resume_reopen = Some(ResumeReopen {
                    adapter_id: pending.adapter_id,
                    next_attempt: Instant::now() + RESUME_REOPEN_RETRY_DELAY,
                    attempts_left: pending.attempts_left - 1,
                });
            } else if self.auto_run {
                self.next_auto_probe = Instant::now() + Duration::from_secs(5);
            }
        }
        true
    }

    fn try_auto_start(&mut self) -> bool {
        if !self.auto_run
            || self.active.is_some()
            || self.driver_busy
            || self.resume_reopen.is_some()
        {
            return false;
        }
        if Instant::now() < self.next_auto_probe {
            return false;
        }
        self.refresh_adapters();
        let matches_pref = |a: &AdapterInfo, pref: &str| {
            a.id.eq_ignore_ascii_case(pref)
                || (a.vid != 0
                    && format!("{:04x}:{:04x}", a.vid, a.pid).eq_ignore_ascii_case(pref))
        };
        let linux_can_reclaim = {
            #[cfg(target_os = "linux")]
            {
                super::transport_linux::has_cap_net_admin()
            }
            #[cfg(not(target_os = "linux"))]
            {
                false
            }
        };
        let ready_id = if let Some(pref) = &self.preferred_adapter_id {
            self.adapters
                .iter()
                .find(|a| (a.direct_ready || linux_can_reclaim) && matches_pref(a, pref))
                .or_else(|| {
                    self.adapters
                        .iter()
                        .find(|a| a.direct_ready && a.is_external == Some(true))
                })
                .or_else(|| self.adapters.iter().find(|a| a.direct_ready))
                .map(|a| a.id.clone())
        } else {
            self.adapters
                .iter()
                .find(|a| a.direct_ready && a.is_external == Some(true))
                .or_else(|| self.adapters.iter().find(|a| a.direct_ready))
                .map(|a| a.id.clone())
        };
        let Some(adapter_id) = ready_id else {
            self.next_auto_probe = Instant::now() + Duration::from_secs(2);
            return false;
        };
        self.start_session(Some(adapter_id), false);
        if self.active.is_none() {
            // Back off after a failed open/firmware init so we don't spin tightly.
            self.next_auto_probe = Instant::now() + Duration::from_secs(5);
        }
        true
    }

    fn step_active(
        &mut self,
        #[cfg(target_os = "linux")] bluez: Option<&Sender<crate::bluetooth::Command>>,
    ) -> bool {
        let Some(session) = self.active.as_mut() else {
            return false;
        };

        // Auto-close bounded "+ Pair Joy-Con" window when timer expires.
        let mut timer_changed = false;
        if let Some(deadline) = session.pairing_deadline
            && Instant::now() >= deadline
        {
            session.pairing_deadline = None;
            if session.pairing_mode {
                let _ = session
                    .host
                    .set_pairing_mode(&mut *session.transport, false);
                session.pairing_mode = false;
                self.notice = Some(
                    "Pairing window ended. Press any normal button on a paired Joy-Con to wake."
                        .into(),
                );
                timer_changed = true;
            }
        }

        if let Err(error) = session.host.step(&mut *session.transport, 10) {
            let label = session.adapter.label.clone();
            self.stop_session(false);
            if self.auto_run {
                self.next_auto_probe = Instant::now() + Duration::from_secs(3);
                self.notice = Some(format!(
                    "Adapter {label} disconnected — waiting to reconnect automatically..."
                ));
            }
            self.error = Some(format!("Direct HCI transport error on {label}: {error}"));
            return true;
        }

        let events: Vec<DirectHciEvent> = session.host.drain_events().collect();
        let received_events = !events.is_empty();
        let now = Instant::now();
        let mut logs_to_push = Vec::new();
        let mut new_notice = None;
        let mut pads_dirty = false;
        let mut raw_reports: Vec<(BdAddr, ControllerKind, Vec<u8>)> = Vec::new();

        for event in events {
            match event {
                DirectHciEvent::AdapterReady { local_addr } => {
                    let stored = session.host.store().len();
                    logs_to_push.push(format!(
                        "Adapter ready on {local_addr} ({stored} stored pairing(s))."
                    ));
                    new_notice = Some(if session.pairing_mode {
                        format!(
                            "Direct HCI ready on {local_addr} — pairing mode on (hold SYNC)."
                        )
                    } else {
                        format!(
                            "Direct HCI ready on {local_addr} — press any button on a paired Joy-Con."
                        )
                    });
                }
                DirectHciEvent::ControllerConnected {
                    addr,
                    kind,
                    reconnect_ms,
                } => {
                    #[cfg(target_os = "linux")]
                    {
                        session.hid_connections.insert(addr);
                        if session.new_bonds.remove(&addr) {
                            self.bonds_to_repair.remove(&addr);
                            notify_bluez_of_direct_pairing(bluez, addr, session.host.local_addr());
                        }
                    }
                    if let Some(ms) = reconnect_ms {
                        session.reconnect_ms.insert(addr, ms);
                    }
                    session
                        .live
                        .entry(addr)
                        .and_modify(|ctrl| ctrl.kind = kind)
                        .or_insert_with(|| ControllerInput {
                            key: format!("direct-hci:{addr}"),
                            kind,
                            link: Link::Bluetooth,
                            battery: 0,
                            charging: false,
                            buttons: Buttons::default(),
                            left_stick: Stick::default(),
                            right_stick: Stick::default(),
                            imu: None,
                        });
                    match reconnect_ms {
                        Some(ms) => {
                            logs_to_push.push(format!(
                                "{} ({addr}) woke in {ms} ms.",
                                kind.label()
                            ));
                            new_notice = Some(format!("{} woke in {ms} ms.", kind.label()));
                        }
                        None => {
                            logs_to_push.push(format!("{} ({addr}) connected.", kind.label()));
                        }
                    }
                    pads_dirty = true;
                }
                DirectHciEvent::ControllerIdentified { addr, kind } => {
                    if let Some(ctrl) = session.live.get_mut(&addr) {
                        ctrl.kind = kind;
                        pads_dirty = true;
                    }
                }
                DirectHciEvent::SetupComplete { addr } => {
                    // Fire a brief Switch-style tactile tick so the player feels
                    // the exact moment a controller finishes waking/reconnecting.
                    session.pending_rumble.insert(addr, CONNECT_TICK_RUMBLE);
                    session
                        .connect_tick_off_at
                        .insert(addr, now + CONNECT_TICK_DURATION);
                }
                DirectHciEvent::ControllerDisconnected { addr, reason } => {
                    #[cfg(target_os = "linux")]
                    session.hid_connections.remove(&addr);
                    session.last_reports.remove(&addr);
                    session.silent_since.remove(&addr);
                    session.nudged_silent.remove(&addr);
                    session.connect_tick_off_at.remove(&addr);
                    session.pending_rumble.remove(&addr);
                    let controller = session.live.remove(&addr);
                    let label = controller.map_or("Controller", |input| input.kind.label());
                    logs_to_push.push(format!(
                        "{label} ({addr}) disconnected (reason 0x{reason:02X})."
                    ));
                    pads_dirty = true;
                }
                DirectHciEvent::InputReport { addr, kind, report } => {
                    let entry = session
                        .live
                        .entry(addr)
                        .or_insert_with(|| ControllerInput {
                            key: format!("direct-hci:{addr}"),
                            kind,
                            link: Link::Bluetooth,
                            battery: 0,
                            charging: false,
                            buttons: Buttons::default(),
                            left_stick: Stick::default(),
                            right_stick: Stick::default(),
                            imu: None,
                        });
                    entry.kind = kind;
                    apply_parsed_report(entry, report);
                    session.last_reports.insert(addr, now);
                    if let Some(since) = session.silent_since.remove(&addr) {
                        let nudged = session.nudged_silent.remove(&addr);
                        let gap_ms = now.duration_since(since).as_millis()
                            + INPUT_REPORT_TIMEOUT.as_millis();
                        logs_to_push.push(format!(
                            "{} ({addr}) resumed after {gap_ms} ms silence{}.",
                            kind.label(),
                            if nudged { " (after 0x03 0x30 nudge)" } else { "" }
                        ));
                    }
                    pads_dirty = true;
                }
                DirectHciEvent::RawHidReport { addr, kind, report } => {
                    raw_reports.push((addr, kind, report));
                    pads_dirty = true;
                }
                DirectHciEvent::PairingStored { addr, kind } => {
                    // A Switch controller only stores one host Bluetooth address at a time.
                    // Remove any now-stale key for this controller from other adapters' stores
                    // so switching back to an older adapter does not show stale sleeping entries.
                    if let Some(active_addr) = session.host.local_addr() {
                        let active_path = super::store::KeyStore::path_for_adapter(active_addr);
                        if let Ok(paths) = super::store::KeyStore::adapter_store_paths() {
                            for path in paths {
                                if path != active_path
                                    && let Ok(mut other) = super::store::KeyStore::load_from(&path)
                                {
                                    let _ = other.remove(addr);
                                }
                            }
                        }
                    }

                    #[cfg(target_os = "linux")]
                    if session.pairing_mode {
                        if session.hid_connections.contains(&addr) {
                            self.bonds_to_repair.remove(&addr);
                            notify_bluez_of_direct_pairing(bluez, addr, session.host.local_addr());
                        } else {
                            session.new_bonds.insert(addr);
                        }
                    }

                    let label = kind.map_or("Controller", ControllerKind::label);
                    logs_to_push.push(format!(
                        "Stored link key for {label} ({addr}) in encrypted store."
                    ));
                    new_notice = Some(format!(
                        "Paired {label}! Hold SYNC on another controller or click Done pairing."
                    ));
                }
                DirectHciEvent::Log(line) => {
                    logs_to_push.push(line);
                }
            }
        }

        // Stop any finished Switch-style connect/reconnect haptic ticks.
        let finished_ticks: Vec<BdAddr> = session
            .connect_tick_off_at
            .iter()
            .filter(|(_, off_at)| now >= **off_at)
            .map(|(&addr, _)| addr)
            .collect();
        for addr in finished_ticks {
            session.connect_tick_off_at.remove(&addr);
            session.pending_rumble.entry(addr).or_insert(RumbleMotors::OFF);
        }
        if !session.pending_rumble.is_empty() {
            session.sync_rumble(Vec::new());
        }

        let released_input = release_stale_inputs(
            &mut session.last_reports,
            &mut session.live,
            now,
            &mut logs_to_push,
        );
        if released_input {
            for &addr in session.live.keys() {
                if !session.last_reports.contains_key(&addr) {
                    session.silent_since.entry(addr).or_insert(now);
                }
            }
        }
        // At 500 ms total silence, send a single `0x03 0x30` nudge in case the
        // controller paused continuous reports without losing the ACL link.
        let nudge_addrs: Vec<BdAddr> = session
            .silent_since
            .iter()
            .filter(|(addr, since)| {
                !session.nudged_silent.contains(addr)
                    && now.duration_since(**since) >= SILENT_NUDGE_DELAY
            })
            .map(|(&addr, _)| addr)
            .collect();
        for addr in nudge_addrs {
            session.nudged_silent.insert(addr);
            let _ = session
                .host
                .nudge_input_mode(session.transport.as_mut(), addr);
        }
        let wedged_addrs: Vec<BdAddr> = session
            .silent_since
            .iter()
            .filter(|(_, since)| now.duration_since(**since) >= DEAD_LINK_TIMEOUT)
            .map(|(&addr, _)| addr)
            .collect();
        let mut need_adapter_reset = false;
        for addr in wedged_addrs {
            session.silent_since.remove(&addr);
            session.nudged_silent.remove(&addr);
            if session
                .last_dead_link_at
                .is_some_and(|prev| now.duration_since(prev) <= Duration::from_millis(1500))
            {
                need_adapter_reset = true;
            }
            session.last_dead_link_at = Some(now);
            if !need_adapter_reset
                && session
                    .host
                    .disconnect_addr(session.transport.as_mut(), addr)
                    .unwrap_or(false)
            {
                logs_to_push.push(format!(
                    "Link silent for >{:.1} s on {addr}; disconnecting so it can reconnect cleanly.",
                    DEAD_LINK_TIMEOUT.as_secs_f32()
                ));
            }
        }
        if need_adapter_reset {
            #[cfg(target_os = "linux")]
            session.hid_connections.clear();
            session.live.clear();
            session.last_reports.clear();
            session.silent_since.clear();
            session.nudged_silent.clear();
            session.connect_tick_off_at.clear();
            session.pending_rumble.clear();
            session.last_dead_link_at = None;
            pads_dirty = true;
            match session.host.start(&mut *session.transport) {
                Ok(()) => {
                    logs_to_push.push(
                        "Multiple links went silent simultaneously; resetting Bluetooth adapter (HCI_Reset) so controllers can reconnect."
                            .into(),
                    );
                }
                Err(error) => {
                    logs_to_push.push(format!("Adapter HCI_Reset recovery failed: {error}"));
                }
            }
        }
        let has_live = !session.live.is_empty();

        if let Some(notice) = new_notice {
            self.notice = Some(notice);
        }
        let pushed_logs = !logs_to_push.is_empty();
        for line in logs_to_push {
            self.push_log(line);
        }
        if !raw_reports.is_empty() && self.settings.virtual_gamepad {
            let kind_setting = self.settings.virtual_gamepad_kind;
            for (addr, kind, report) in raw_reports {
                let key = format!("direct-hci:{addr}");
                let uniq = addr.to_string();
                self.virtual_pads.push_raw_hid_report(
                    true,
                    kind_setting,
                    &key,
                    kind,
                    &uniq,
                    &report,
                );
            }
        }
        if pads_dirty
            || released_input
            || self.settings.dsu_server
            || (self.settings.virtual_gamepad && has_live)
        {
            self.sync_virtual_pads();
        }
        received_events || released_input || timer_changed || pads_dirty || pushed_logs
    }

    fn build_snapshot(&self) -> DirectHciSnapshot {
        let mut snap = DirectHciSnapshot::initial(self.settings);
        snap.auto_run = self.auto_run;
        snap.probed = self.probed;
        snap.driver_busy = self.driver_busy;
        snap.needs_relaunch = self.needs_relaunch;
        snap.adapters = self.adapters.clone();
        snap.driver_available = self.virtual_pads.driver_available();
        snap.dsu_status = self.virtual_pads.dsu_status();
        snap.outputs = self.virtual_pads.outputs();
        snap.logs = self.logs.iter().cloned().collect();
        snap.error = self.error.clone().or_else(|| {
            if self.active.is_some() && (self.settings.virtual_gamepad || self.settings.dsu_server) {
                let pad_err = self.virtual_pads.error();
                if pad_err.is_some() && pad_err == self.dismissed_pad_error {
                    None
                } else {
                    pad_err
                }
            } else {
                None
            }
        });
        snap.notice = self.notice.clone();
        #[cfg(target_os = "linux")]
        {
            snap.bonds_to_repair = self.bonds_to_repair.len();
        }

        if let Some(session) = &self.active {
            snap.running = true;
            snap.ready = session.host.is_ready();
            snap.pairing_mode = session.pairing_mode;
            snap.pairing_seconds_left = session.pairing_deadline.map(|deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs() as u32
            });
            snap.selected_adapter = Some(session.adapter.clone());
            snap.local_addr = session.host.local_addr();
            snap.firmware_status = Some(session.firmware_status.clone());
            snap.controllers = session.live.values().cloned().collect();
            for (addr, ms) in &session.reconnect_ms {
                snap.reconnect_ms_by_key
                    .insert(format!("direct-hci:{addr}"), *ms);
            }
            snap.paired_controllers = session
                .host
                .store()
                .all()
                .map(|entry| PairedSummary {
                    addr: entry.addr,
                    kind: entry.kind,
                    connected: session.live.contains_key(&entry.addr),
                    last_reconnect_ms: session.reconnect_ms.get(&entry.addr).copied(),
                })
                .collect();
        }

        snap
    }
}

#[cfg(target_os = "linux")]
fn notify_bluez_of_direct_pairing(
    bluez: Option<&Sender<crate::bluetooth::Command>>,
    controller: BdAddr,
    adapter: Option<BdAddr>,
) {
    if let (Some(bluez), Some(adapter)) = (bluez, adapter)
        && bluez
            .send(crate::bluetooth::Command::RemoveBondAfterDirectPairing {
                controller,
                adapter,
            })
            .is_err()
    {
        tracing::warn!(%controller, "BlueZ worker unavailable after Instant Wake pairing");
    }
}

#[cfg(windows)]
fn boost_worker_thread_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

fn run_worker(
    shared: Arc<Mutex<DirectHciSnapshot>>,
    command_rx: Receiver<DirectHciCommand>,
    initial_settings: InputSettings,
    #[cfg(target_os = "linux")] bluez: Option<Sender<crate::bluetooth::Command>>,
) {
    #[cfg(windows)]
    boost_worker_thread_priority();

    let mut state = WorkerState::new(initial_settings);
    let mut resume_watcher = power::ResumeWatcher::start();
    let mut sleep_detector = power::SleepDetector::new(power::DEFAULT_SLEEP_GAP_THRESHOLD);
    publish(&shared, state.build_snapshot());

    let mut last_publish = Instant::now();
    let mut snapshot_dirty = false;
    let mut last_idle_adapter_refresh = Instant::now();
    loop {
        if state.active.is_some() {
            let os_resumed = resume_watcher.take_resumed();
            let clock_gap = sleep_detector.poll();
            if os_resumed || clock_gap.is_some() {
                let reason = if os_resumed {
                    "OS power event".to_string()
                } else {
                    format!("{}s clock gap", clock_gap.unwrap_or_default().as_secs())
                };
                if state.handle_system_resume(&reason) {
                    sleep_detector.reset();
                    publish(&shared, state.build_snapshot());
                    last_publish = Instant::now();
                    snapshot_dirty = false;
                    continue;
                }
            }
            let mut immediate_publish = false;
            loop {
                match command_rx.try_recv() {
                    Ok(cmd) => {
                        dispatch_cmd(&shared, &mut state, cmd);
                        snapshot_dirty = true;
                        immediate_publish = true;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        state.stop_session(false);
                        return;
                    }
                }
            }
            if state.step_active(
                #[cfg(target_os = "linux")]
                bluez.as_ref(),
            ) {
                snapshot_dirty = true;
            }
            if !snapshot_dirty
                && state
                    .active
                    .as_ref()
                    .is_some_and(|s| s.pairing_deadline.is_some())
                && last_publish.elapsed() >= Duration::from_millis(500)
            {
                snapshot_dirty = true;
            }
            if snapshot_dirty
                && (immediate_publish
                    || state.active.is_none()
                    || last_publish.elapsed() >= Duration::from_millis(50))
            {
                publish(&shared, state.build_snapshot());
                last_publish = Instant::now();
                snapshot_dirty = false;
            }
        } else {
            // Drain any stale resume notifications while idle so a freshly
            // started session is not immediately torn down on its first tick.
            let _ = resume_watcher.take_resumed();
            sleep_detector.reset();
            match command_rx.recv_timeout(Duration::from_millis(250)) {
                Ok(cmd) => {
                    dispatch_cmd(&shared, &mut state, cmd);
                    publish(&shared, state.build_snapshot());
                    last_publish = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if state.try_resume_reopen() || state.try_auto_start() {
                        publish(&shared, state.build_snapshot());
                        last_publish = Instant::now();
                    } else if last_idle_adapter_refresh.elapsed() >= Duration::from_secs(2) {
                        last_idle_adapter_refresh = Instant::now();
                        let prev = state.adapters.clone();
                        state.refresh_adapters();
                        if state.adapters != prev {
                            publish(&shared, state.build_snapshot());
                            last_publish = Instant::now();
                        }
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

fn dispatch_cmd(
    shared: &Arc<Mutex<DirectHciSnapshot>>,
    state: &mut WorkerState,
    cmd: DirectHciCommand,
) {
    let is_driver_op = matches!(
        cmd,
        DirectHciCommand::BindWinUsb { .. }
            | DirectHciCommand::RestoreWindowsBluetooth { .. }
            | DirectHciCommand::SetupLinuxVirtualDevices
    );
    if is_driver_op {
        state.driver_busy = true;
        state.notice = Some(if cfg!(target_os = "linux") {
            "Applying system setup (approve Polkit password prompt if shown)...".into()
        } else {
            "Switching USB driver (approve UAC if prompted)...".into()
        });
        publish(shared, state.build_snapshot());
    }
    state.handle_command(cmd);
    if is_driver_op {
        state.driver_busy = false;
    }
}

fn publish(shared: &Arc<Mutex<DirectHciSnapshot>>, snapshot: DirectHciSnapshot) {
    if let Ok(mut guard) = shared.lock() {
        *guard = snapshot;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_controller_releases_its_controls_while_the_other_keeps_reporting() {
        let left = BdAddr::parse("02:AA:BB:CC:DD:01").unwrap();
        let right = BdAddr::parse("02:AA:BB:CC:DD:02").unwrap();
        let started = Instant::now();
        let mut last_reports = HashMap::from([
            (left, started),
            (right, started + Duration::from_millis(100)),
        ]);
        let controller = |addr, kind| ControllerInput {
            key: format!("direct-hci:{addr}"),
            kind,
            link: Link::Bluetooth,
            battery: 6,
            charging: true,
            buttons: Buttons { zl: true, ..Buttons::default() },
            left_stick: Stick::from_raw(500, 2048),
            right_stick: Stick::from_raw(3000, 2048),
            imu: Some(crate::input::ImuSample::default()),
        };
        let mut live = BTreeMap::from([
            (left, controller(left, ControllerKind::JoyConLeft)),
            (right, controller(right, ControllerKind::JoyConRight)),
        ]);
        let mut logs = Vec::new();
        let deadline = started + INPUT_REPORT_TIMEOUT;
        assert!(!release_stale_inputs(
            &mut last_reports,
            &mut live,
            deadline - Duration::from_millis(1),
            &mut logs,
        ));
        assert!(release_stale_inputs(&mut last_reports, &mut live, deadline, &mut logs));
        assert_eq!(live[&left].buttons, Buttons::default());
        assert_eq!(live[&left].left_stick, Stick::default());
        assert_eq!(live[&left].right_stick, Stick::default());
        assert_eq!(live[&left].imu, None);
        assert_eq!(live[&left].battery, 6);
        assert!(live[&left].charging);
        assert!(live[&right].buttons.zl);
        assert_ne!(live[&right].right_stick, Stick::default());
        assert!(!release_stale_inputs(&mut last_reports, &mut live, deadline, &mut logs));
        assert_eq!(logs.len(), 1);
    }

    #[test]
    fn initial_snapshot_reflects_platform_and_settings() {
        let settings = InputSettings {
            monitoring: true,
            virtual_gamepad: true,
            virtual_gamepad_kind: crate::config::VirtualGamepadKind::DualShock4,
            dsu_server: true,
            merge_joycons: false,
            swap_ab_xy: true,
        };
        let snap = DirectHciSnapshot::initial(settings);
        assert_eq!(snap.supported, cfg!(any(windows, target_os = "linux")));
        assert!(!snap.running);
        assert!(!snap.ready);
        assert!(snap.virtual_gamepad);
        assert!(!snap.merge_joycons);
        assert!(snap.swap_ab_xy);
        assert!(snap.controllers.is_empty());
    }

    struct DummyTransport;

    impl HciTransport for DummyTransport {
        fn send_cmd(&mut self, _opcode: u16, _params: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn send_acl(&mut self, _handle: u16, _pb_flag: u8, _payload: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn poll_packet(&mut self, _timeout_ms: u32) -> Result<Option<super::super::HciInbound>, String> {
            Ok(None)
        }
    }

    fn dummy_active_session(id: &str) -> ActiveSession {
        ActiveSession {
            transport: Box::new(DummyTransport),
            host: HciHost::new(false),
            adapter: AdapterInfo {
                id: id.into(),
                instance_id: None,
                label: "Test Bluetooth Radio".into(),
                vid: 0x0BDA,
                pid: 0xB850,
                direct_ready: true,
                driver_hint: "WinUSB".into(),
                is_external: Some(true),
            },
            firmware_status: "test".into(),
            pairing_mode: false,
            pairing_deadline: None,
            live: BTreeMap::new(),
            last_reports: HashMap::new(),
            silent_since: HashMap::new(),
            nudged_silent: HashSet::new(),
            connect_tick_off_at: HashMap::new(),
            last_dead_link_at: None,
            pending_rumble: BTreeMap::new(),
            rumble_retry_at: Instant::now(),
            reconnect_ms: HashMap::new(),
            #[cfg(target_os = "linux")]
            new_bonds: Default::default(),
            #[cfg(target_os = "linux")]
            hid_connections: Default::default(),
        }
    }

    #[test]
    fn system_resume_schedules_reopen_and_coalesces_duplicates() {
        let mut state = WorkerState::new(InputSettings::default());
        state.auto_run = true;
        state.active = Some(dummy_active_session("usb-bt-test"));

        assert!(state.handle_system_resume("OS power event"));
        assert!(state.active.is_none());
        let pending = state.resume_reopen.as_ref().expect("reopen should be scheduled");
        assert_eq!(pending.adapter_id, "usb-bt-test");
        assert_eq!(pending.attempts_left, RESUME_REOPEN_MAX_ATTEMPTS);
        // Auto-start must wait for the resume reopen delay instead of racing it.
        assert!(!state.try_auto_start());

        // Duplicate resume event within cooldown is coalesced even if a session is active.
        state.active = Some(dummy_active_session("usb-bt-test"));
        assert!(!state.handle_system_resume("15s clock gap"));
        assert!(state.active.is_some());

        // Explicit Stop cancels any pending resume reopen.
        state.handle_command(DirectHciCommand::Stop {
            sleep_controllers: false,
        });
        assert!(state.resume_reopen.is_none());
    }
}
