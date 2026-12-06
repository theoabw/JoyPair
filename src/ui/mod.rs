//! Compact GPUI pairing window. Bluetooth work belongs to the backend worker.

mod direct_hci;
mod preview;
mod settings;
mod theme;
#[cfg(windows)]
mod updates;
#[cfg(windows)]
mod tray;
#[cfg(target_os = "linux")]
#[path = "tray_linux.rs"]
mod tray;

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, OnceLock},
    time::Duration,
};

use gpui::{
    AnyElement, App, Application, Bounds, Context, Div, FontWeight, Image, ImageFormat,
    IntoElement, Render, Task, Timer, Window, WindowBounds, WindowOptions, div, img, prelude::*,
    px, rgb, rgba, size,
};

const APP_LOGO_DARK_PNG: &[u8] = include_bytes!("../../resources/joypair.png");
const APP_LOGO_LIGHT_PNG: &[u8] = include_bytes!("../../resources/joypair-light.png");

fn app_logo_image(is_dark: bool) -> Arc<Image> {
    static LOGO_DARK: OnceLock<Arc<Image>> = OnceLock::new();
    static LOGO_LIGHT: OnceLock<Arc<Image>> = OnceLock::new();
    if is_dark {
        LOGO_DARK
            .get_or_init(|| {
                Arc::new(Image::from_bytes(
                    ImageFormat::Png,
                    APP_LOGO_DARK_PNG.to_vec(),
                ))
            })
            .clone()
    } else {
        LOGO_LIGHT
            .get_or_init(|| {
                Arc::new(Image::from_bytes(
                    ImageFormat::Png,
                    APP_LOGO_LIGHT_PNG.to_vec(),
                ))
            })
            .clone()
    }
}

use crate::bluetooth::{
    AdapterState, BluetoothService, Command, Device, Event, HidStatus, Side, Snapshot,
};
use crate::config::AppMode;
use crate::direct_hci::{
    AdapterInfo,
    service::{DirectHciService, DirectHciSnapshot},
};
use crate::input::{
    ControllerInput, ControllerKind, InputService, InputSettings, InputSnapshot, Stick,
};

#[cfg(target_os = "linux")]
const CONNECTION_REASON: &str = "Standard Bluetooth mode has no supported call that forces a sleeping Joy-Con to wake. A paired controller reconnects only when BlueZ accepts the controller's own bonded connection. JoyPair doesn't fake a connection or claim that pressing a button will fix it.";
#[cfg(not(target_os = "linux"))]
const CONNECTION_REASON: &str = "Windows has no supported call that forces a Classic HID reconnect. A paired controller reconnects only when Windows accepts the controller's own connection, and some Bluetooth adapters fail at that step. JoyPair doesn't fake a connection or claim that pressing a button will fix it.";

#[cfg(target_os = "linux")]
const RECONNECT_HINT: &str = "BlueZ hasn't re-established this link yet. If a paired Joy-Con fails to reconnect or wasn't bonded, remove it and pair again (or use Instant Wake Mode with a dedicated USB dongle).";
#[cfg(not(target_os = "linux"))]
const RECONNECT_HINT: &str = "Windows hasn't re-established this link. Some Bluetooth adapters can't reconnect a paired controller, so it has to be paired again. With immediate unpairing on, JoyPair handles that for you.";

/// Launch the native GPUI window on the calling main thread.
/// Set JOYPAIR_AUTO_SCAN=0 to disable discovery at startup.
pub fn run() -> Result<(), String> {
    run_with_options(false)
}

/// Launch the native GPUI window, optionally starting hidden in the tray
/// (`--minimized`) when launched at OS login.
pub fn run_with_options(start_minimized: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let app_id = if std::env::current_exe()
        .is_ok_and(|exe| exe == std::path::Path::new("/usr/bin/joypair"))
        && std::path::Path::new("/usr/share/applications/io.github.theoabw.JoyPair.desktop").is_file()
    {
        "io.github.theoabw.JoyPair"
    } else {
        crate::startup::ensure_linux_desktop_icon(APP_LOGO_DARK_PNG);
        "joypair"
    };
    #[cfg(not(target_os = "linux"))]
    let app_id = "joypair";

    let auto_scan = auto_scan_enabled(std::env::var("JOYPAIR_AUTO_SCAN").ok().as_deref());
    let preview_mode = preview_enabled(std::env::var("JOYPAIR_PREVIEW").ok().as_deref());
    let startup_error = Rc::new(RefCell::new(None::<String>));
    let error_slot = startup_error.clone();
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(880.0), px(840.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(680.0), px(560.0))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("JoyPair".into()),
                ..Default::default()
            }),
            app_id: Some(app_id.into()),
            ..Default::default()
        };
        let mut hide_on_launch = false;
        match cx.open_window(options, |window, cx| {
            let entity = cx.new(|cx| PairingApp::new(cx, auto_scan, preview_mode));
            hide_on_launch = start_minimized && entity.read(cx).should_hide_to_tray();
            let close_entity = entity.clone();
            window.on_window_should_close(cx, move |window, cx| {
                let should_hide = close_entity.read(cx).should_hide_to_tray();
                if should_hide {
                    #[cfg(windows)]
                    {
                        let _ = window;
                        hide_joypair_window();
                    }
                    #[cfg(target_os = "linux")]
                    {
                        window.minimize_window();
                    }
                    false
                } else {
                    true
                }
            });
            entity
        }) {
            Ok(window_handle) => {
                if hide_on_launch {
                    #[cfg(windows)]
                    hide_joypair_window();
                    #[cfg(target_os = "linux")]
                    let _ = window_handle.update(cx, |_, window, _| {
                        window.minimize_window();
                    });
                } else {
                    #[cfg(windows)]
                    show_joypair_window();
                    let _ = window_handle.update(cx, |_, window, _| {
                        window.activate_window();
                    });
                    cx.activate(true);
                }
            }
            Err(error) => {
                *error_slot.borrow_mut() =
                    Some(format!("Couldn't open the JoyPair window: {error}"));
                cx.quit();
            }
        }
    });
    match Rc::try_unwrap(startup_error) {
        Ok(slot) => match slot.into_inner() {
            Some(error) => Err(error),
            None => Ok(()),
        },
        Err(_) => Ok(()),
    }
}

#[cfg(windows)]
fn hide_joypair_window() {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_HIDE, ShowWindow};
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, windows::core::w!("JoyPair")) {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn hide_joypair_window() {}

#[cfg(windows)]
fn show_joypair_window() {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, windows::core::w!("JoyPair")) {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn show_joypair_window() {}

#[cfg(windows)]
fn sync_windows_titlebar_theme(is_dark: bool) {
    use std::cell::Cell;
    use windows::Win32::{
        Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
        UI::WindowsAndMessaging::FindWindowW,
    };
    thread_local! {
        static LAST_DARK: Cell<Option<bool>> = const { Cell::new(None) };
    }
    if LAST_DARK.with(|slot| slot.get()) == Some(is_dark) {
        return;
    }
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, windows::core::w!("JoyPair")) {
            let value: i32 = i32::from(is_dark);
            if DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&value as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
            {
                LAST_DARK.with(|slot| slot.set(Some(is_dark)));
            }
        }
    }
}

#[cfg(not(windows))]
fn sync_windows_titlebar_theme(_is_dark: bool) {}

fn preview_enabled(value: Option<&str>) -> bool {
    cfg!(all(debug_assertions, not(windows))) && value == Some("1")
}

fn auto_scan_enabled(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Controllers,
    Settings,
}

#[derive(Default)]
struct ViewState {
    snapshot: Option<Snapshot>,
    error: Option<String>,
    notice: Option<String>,
    pending_removal: Option<Device>,
    #[cfg(target_os = "linux")]
    bluez_bonds_to_repair: std::collections::HashSet<String>,
    details_open: bool,
}

impl ViewState {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Snapshot(snapshot) => {
                #[cfg(target_os = "linux")]
                if !self.bluez_bonds_to_repair.is_empty() {
                    for device in snapshot.devices.iter().filter(|device| device.paired) {
                        if let Some((_, address)) = device.id.rsplit_once("/dev_") {
                            self.bluez_bonds_to_repair.remove(&address.replace('_', ""));
                        }
                    }
                }
                self.snapshot = Some(snapshot);
            }
            #[cfg(target_os = "linux")]
            Event::NewBluezPairing(_) => {}
            #[cfg(target_os = "linux")]
            Event::BluezBondRemoved(address) => {
                self.bluez_bonds_to_repair.insert(address);
            }
            Event::Error(error) => {
                self.error = Some(error);
                self.notice = None;
            }
            Event::Notice(notice) => self.notice = Some(notice),
        }
    }

    fn busy(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.scanning || snapshot.busy.is_some())
    }

    fn supported(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.supported)
    }

    fn controls_enabled(&self, submitted: bool) -> bool {
        self.supported()
            && !submitted
            && self.snapshot.as_ref().is_some_and(|snapshot| {
                matches!(snapshot.adapter, AdapterState::On) && snapshot.busy.is_none()
            })
    }

    fn scan_enabled(&self, submitted: bool) -> bool {
        // Rechecking the radio is read-only and must remain possible when off
        // or unknown. Pairing and removal require the stricter On gate above.
        self.supported()
            && !submitted
            && self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.scanning && snapshot.busy.is_none())
    }
}

struct PairingApp {
    backend: BluetoothService,
    state: ViewState,
    submitted: bool,
    preview_mode: bool,
    settings: settings::Settings,
    poll_task: Option<Task<()>>,
    view: View,
    input: InputService,
    input_snapshot: InputSnapshot,
    direct_hci: DirectHciService,
    direct_hci_snapshot: DirectHciSnapshot,
    #[cfg(target_os = "linux")]
    direct_handoff: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    #[cfg(target_os = "linux")]
    direct_handoff_error: Option<String>,
    selected_direct_adapter_id: Option<String>,
    pending_direct_bind: Option<AdapterInfo>,
    direct_advanced_open: bool,
    direct_log_open: bool,
    expanded_input_cards: std::collections::HashSet<String>,
    quitting: bool,
    #[cfg(windows)]
    updates: Option<updates::Updates>,
    #[cfg(any(windows, target_os = "linux"))]
    tray: Option<tray::Tray>,
}

impl Drop for PairingApp {
    fn drop(&mut self) {
        if !self.preview_mode && self.direct_hci_snapshot.running {
            let sleep = self.settings.config.direct_hci_sleep_on_stop
                && !self.direct_hci_snapshot.controllers.is_empty();
            self.direct_hci.stop_host(sleep);
            if sleep {
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

impl PairingApp {
    fn should_hide_to_tray(&self) -> bool {
        #[cfg(any(windows, target_os = "linux"))]
        let has_tray = self.tray.is_some();
        #[cfg(not(any(windows, target_os = "linux")))]
        let has_tray = false;

        !self.quitting
            && !self.preview_mode
            && has_tray
            && self.settings.config.mode == AppMode::DirectHci
            && self.settings.config.minimize_to_tray
    }

    fn new(cx: &mut Context<Self>, auto_scan: bool, preview_mode: bool) -> Self {
        let mut config = if preview_mode {
            preview::config()
        } else {
            crate::config::Config::load()
        };
        if !preview_mode {
            config.start_with_windows = crate::startup::is_start_with_os_enabled();
        }
        let input_settings = InputSettings::from_config(&config);
        let start_view = std::env::var("JOYPAIR_START_VIEW").ok();
        let initial_view = match start_view.as_deref() {
            Some("settings") => View::Settings,
            _ => View::Controllers,
        };
        let backend = BluetoothService::start_with_auto_scan(
            auto_scan && !preview_mode && config.mode == AppMode::WindowsBluetooth,
        );
        #[cfg(target_os = "linux")]
        let direct_hci = DirectHciService::start_with_bluez(input_settings, backend.command_sender());
        #[cfg(not(target_os = "linux"))]
        let direct_hci = DirectHciService::start(input_settings);
        #[cfg(windows)]
        let updates = (!preview_mode && crate::updater::enabled())
            .then(|| updates::Updates::new(config.automatic_update_checks));
        let mut native_input_settings = input_settings;
        if config.mode == AppMode::DirectHci {
            native_input_settings.virtual_gamepad = false;
            native_input_settings.dsu_server = false;
        }
        let mut app = Self {
            backend,
            state: ViewState::default(),
            submitted: false,
            preview_mode,
            settings: settings::Settings::new(config),
            poll_task: None,
            view: initial_view,
            input: InputService::start(native_input_settings),
            input_snapshot: InputSnapshot::empty(native_input_settings),
            direct_hci,
            direct_hci_snapshot: DirectHciSnapshot::initial(input_settings),
            #[cfg(target_os = "linux")]
            direct_handoff: None,
            #[cfg(target_os = "linux")]
            direct_handoff_error: None,
            selected_direct_adapter_id: None,
            pending_direct_bind: None,
            direct_advanced_open: false,
            direct_log_open: false,
            expanded_input_cards: std::collections::HashSet::new(),
            quitting: false,
            #[cfg(windows)]
            updates,
            #[cfg(any(windows, target_os = "linux"))]
            tray: None,
        };
        #[cfg(any(windows, target_os = "linux"))]
        if !preview_mode {
            match tray::Tray::new() {
                Ok(tray) => app.tray = Some(tray),
                Err(error) => {
                    tracing::warn!(%error, "Tray icon unavailable");
                }
            }
        }
        if preview_mode {
            app.state.snapshot = Some(preview::snapshot());
            app.settings.initial_sent = true;
            app.input_snapshot = preview::input_snapshot();
        } else {
            app.sync_services_for_mode();
        }
        // Drain the initial snapshot without waiting for discovery.
        app.poll();
        app.poll_task = Some(cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(50)).await;
                if this
                    .update(cx, |this, cx| {
                        this.poll();
                        #[cfg(windows)]
                        if let Some(updates) = &mut this.updates {
                            updates.poll(this.settings.config.automatic_update_checks);
                        }
                        #[cfg(target_os = "linux")]
                        if this.direct_hci_snapshot.needs_relaunch && !this.quitting {
                            this.quitting = true;
                            if let Ok(exe) = std::env::current_exe() {
                                let _ = std::process::Command::new(exe)
                                    .arg("--relaunch")
                                    .spawn();
                            }
                            cx.quit();
                            return;
                        }
                        this.poll_tray(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        app
    }

    #[cfg_attr(not(any(windows, target_os = "linux")), allow(unused_variables))]
    fn poll_tray(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(tray) = &self.tray {
            for action in tray.poll() {
                match action {
                    tray::Action::Show => {
                        #[cfg(windows)]
                        show_joypair_window();
                        for handle in cx.windows() {
                            let _ = handle.update(cx, |_, window, _| {
                                window.activate_window();
                            });
                        }
                        cx.activate(true);
                    }
                    tray::Action::Quit => {
                        self.quitting = true;
                        if self.direct_hci_snapshot.running {
                            let sleep = self.settings.config.direct_hci_sleep_on_stop
                                && !self.direct_hci_snapshot.controllers.is_empty();
                            self.direct_hci.stop_host(sleep);
                            if sleep {
                                std::thread::sleep(Duration::from_millis(250));
                            }
                        }
                        cx.quit();
                        return;
                    }
                }
            }

            if self.settings.config.mode == AppMode::DirectHci {
                let (heading, _) = direct_hci::direct_hci_heading(&self.direct_hci_snapshot);
                tray.set_direct_status(&format!("JoyPair (Instant Wake): {heading}"));
            } else {
                let snapshot = self.state.snapshot.as_ref();
                tray.set_status(
                    snapshot.map_or(0, |snapshot| {
                        snapshot
                            .devices
                            .iter()
                            .filter(|device| device.paired)
                            .count()
                    }),
                    snapshot.map_or(0, |snapshot| {
                        snapshot
                            .devices
                            .iter()
                            .filter(|device| device.bluetooth_connected == Some(true))
                            .count()
                    }),
                    snapshot.map_or(0, |snapshot| {
                        snapshot
                            .devices
                            .iter()
                            .filter(|device| device.hid_status == HidStatus::Available)
                            .count()
                    }),
                    snapshot.map_or(0, |snapshot| {
                        snapshot
                            .devices
                            .iter()
                            .filter(|device| device.bluetooth_connected.is_none())
                            .count()
                    }),
                    snapshot.map(|snapshot| &snapshot.adapter),
                    self.state.busy() || self.submitted,
                );
            }
        }
    }

    fn poll(&mut self) {
        if self.preview_mode {
            return;
        }
        for event in self.backend.drain_events() {
            #[cfg(target_os = "linux")]
            if let Event::NewBluezPairing(addr) = &event {
                self.direct_hci.remove_bond_after_bluez_pairing(*addr);
                continue;
            }
            // A backend event acknowledges a queued command. The snapshot's busy
            // flag remains authoritative while that operation runs.
            self.submitted = false;
            self.state.apply(event);
        }
        self.input_snapshot = self.input.snapshot();
        let was_driver_busy = self.direct_hci_snapshot.driver_busy;
        self.direct_hci_snapshot = self.direct_hci.snapshot();
        #[cfg(target_os = "linux")]
        if let Some(reply) = &self.direct_handoff {
            use std::sync::mpsc::TryRecvError;

            let result = match reply.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Disconnected) => Some(Err(
                    "BlueZ worker stopped during the controller handoff.".into(),
                )),
                Err(TryRecvError::Empty) => None,
            };
            if let Some(result) = result {
                self.direct_handoff = None;
                if self.settings.config.mode == AppMode::DirectHci {
                    match result {
                        Ok(()) if self.direct_hci_snapshot.ready => {
                            self.direct_hci.begin_pairing_window(60);
                        }
                        Ok(()) => {
                            self.direct_handoff_error =
                                Some("Instant Wake stopped before pairing could start.".into());
                        }
                        Err(error) => self.direct_handoff_error = Some(error),
                    }
                }
            }
        }
        if was_driver_busy && !self.direct_hci_snapshot.driver_busy {
            self.input.rescan();
        }
        if self.state.supported() && !self.settings.initial_sent {
            self.settings.initial_sent = true;
            // Both modes default to off in the worker. Only send an enabled
            // saved setting, so a default launch does not emit two notices.
            if self.settings.config.auto_repair
                && let Err(error) = self.backend.send(Command::SetAutoRepair(true))
            {
                self.state.error = Some(format!(
                    "Could not apply the saved unpairing setting: {error}. Restart JoyPair before relying on it."
                ));
            }
            if self.settings.config.auto_pair_any
                && let Err(error) = self.backend.send(Command::SetAutoPairAny(true))
            {
                self.state.error = Some(format!(
                    "Could not apply the saved automatic pairing setting: {error}. Restart JoyPair before relying on it."
                ));
            }
        }
    }

    fn submit(&mut self, command: Command, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.state.notice = Some("Design preview: no Bluetooth operation was sent.".into());
            cx.notify();
            return;
        }
        self.state.error = None;
        self.state.notice = None;
        match self.backend.send(command) {
            Ok(()) => self.submitted = true,
            Err(error) => {
                self.state.error = Some(format!(
                    "Could not start the operation: {error}. Restart JoyPair if its Bluetooth worker has stopped."
                ))
            }
        }
        cx.notify();
    }

    fn controls_enabled(&self) -> bool {
        self.state.controls_enabled(self.submitted)
    }

    fn scan_enabled(&self) -> bool {
        self.state.scan_enabled(self.submitted)
    }

    fn apply_unpair(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.state.notice = Some("Design preview: settings were not saved or applied.".into());
            cx.notify();
            return;
        }
        let mut next = self.settings.config.clone();
        next.auto_repair = enabled;
        let save_error = next.save().err();
        if enabled && let Some(error) = &save_error {
            self.state.error = Some(format!(
                "Immediate unpairing stays off because its setting could not be saved: {error}"
            ));
            cx.notify();
            return;
        }
        self.settings.config = next;
        if let Err(error) = self.backend.send(Command::SetAutoRepair(enabled)) {
            self.state.error = Some(format!(
                "The setting was saved but could not reach the Bluetooth worker: {error}. Restart JoyPair before relying on it."
            ));
        } else if let Some(error) = save_error {
            self.state.error = Some(format!(
                "Unpairing was disabled for this run, but its setting could not be saved: {error}."
            ));
        }
        cx.notify();
    }

    fn apply_auto_pair(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.state.notice = Some("Design preview: settings were not saved or applied.".into());
            cx.notify();
            return;
        }
        let mut next = self.settings.config.clone();
        next.auto_pair_any = enabled;
        let save_error = next.save().err();
        self.settings.config = next;
        if let Err(error) = self.backend.send(Command::SetAutoPairAny(enabled)) {
            self.state.error = Some(format!(
                "Automatic pairing was saved but could not reach the Bluetooth worker: {error}. Restart JoyPair before relying on it."
            ));
        } else if let Some(error) = save_error {
            self.state.error = Some(format!(
                "Automatic pairing changed for this run, but its setting could not be saved: {error}."
            ));
        }
        cx.notify();
    }

    fn input_settings(&self) -> InputSettings {
        InputSettings::from_config(&self.settings.config)
    }

    fn apply_input_settings(&mut self, mut next: InputSettings, cx: &mut Context<Self>) {
        if !next.monitoring && self.settings.config.mode != AppMode::DirectHci {
            next.virtual_gamepad = false;
            next.dsu_server = false;
        }
        if next.virtual_gamepad || next.dsu_server {
            next.monitoring = true;
        }
        if self.preview_mode {
            self.settings.config.input_monitoring = next.monitoring;
            self.settings.config.virtual_gamepad = next.virtual_gamepad;
            self.settings.config.virtual_gamepad_kind = next.virtual_gamepad_kind;
            self.settings.config.dsu_server = next.dsu_server;
            self.settings.config.merge_joycons = next.merge_joycons;
            self.settings.config.swap_ab_xy = next.swap_ab_xy;
            self.input_snapshot.monitoring = next.monitoring;
            self.input_snapshot.virtual_gamepad = next.virtual_gamepad;
            self.input_snapshot.virtual_gamepad_kind = next.virtual_gamepad_kind;
            self.input_snapshot.dsu_server = next.dsu_server;
            self.input_snapshot.merge_joycons = next.merge_joycons;
            self.input_snapshot.swap_ab_xy = next.swap_ab_xy;
            self.state.notice = Some("Design preview: settings were not saved or applied.".into());
            cx.notify();
            return;
        }
        let mut config = self.settings.config.clone();
        config.input_monitoring = next.monitoring;
        config.virtual_gamepad = next.virtual_gamepad;
        config.virtual_gamepad_kind = next.virtual_gamepad_kind;
        config.dsu_server = next.dsu_server;
        config.merge_joycons = next.merge_joycons;
        config.swap_ab_xy = next.swap_ab_xy;
        let save_error = config.save().err();
        self.settings.config = config;
        self.direct_hci.update_input_settings(next);
        let mut native_next = next;
        if self.settings.config.mode == AppMode::DirectHci || self.direct_hci_snapshot.running {
            native_next.virtual_gamepad = false;
            native_next.dsu_server = false;
        }
        self.input.update_settings(native_next);
        if let Some(error) = save_error {
            self.state.error = Some(format!(
                "Input settings changed for this run, but could not be saved: {error}"
            ));
        }
        cx.notify();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let snapshot = self.state.snapshot.as_ref();
        let pairing_secs = snapshot.and_then(|s| s.pairing_seconds_left);
        let (heading, color) = match snapshot {
            None => ("Checking Bluetooth...".into(), theme::palette().yellow),
            Some(snapshot) if !snapshot.supported => {
                ("Unsupported platform".into(), theme::palette().yellow)
            }
            Some(snapshot) if !matches!(snapshot.adapter, AdapterState::On) => (
                radio_heading(&snapshot.adapter).into(),
                theme::palette().yellow,
            ),
            Some(_) if pairing_secs.is_some() => (
                format!(
                    "Pairing: hold SYNC on your Joy-Con ({}s)",
                    pairing_secs.unwrap_or(0)
                ),
                theme::palette().accent,
            ),
            Some(_) => ("Bluetooth is on".into(), theme::palette().green),
        };
        let scan_enabled = self.scan_enabled();
        let controls_enabled = self.controls_enabled();
        let mut actions = div().flex().items_center().gap_2();
        if cfg!(target_os = "linux") {
            if let Some(secs) = pairing_secs {
                actions = actions.child(theme::button(
                    "bt-cancel-pair",
                    format!("Done pairing ({secs}s)"),
                    true,
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.submit(Command::CancelPairingWindow, cx);
                    }),
                ));
            } else {
                actions = actions.child(theme::button(
                    "bt-pair-new",
                    "+ Pair Joy-Con",
                    controls_enabled,
                    theme::Tone::Primary,
                    cx.listener(|this, _, _, cx| {
                        this.submit(Command::BeginPairingWindow(60), cx);
                    }),
                ));
            }
        } else {
            actions = actions.child(theme::button(
                "scan",
                "Scan",
                scan_enabled,
                theme::Tone::Primary,
                cx.listener(|this, _, _, cx| {
                    this.submit(Command::Scan, cx);
                }),
            ));
        }
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_6()
            .py_4()
            .border_b_1()
            .border_color(rgb(theme::palette().border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .child("Controllers"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(theme::dot(color))
                            .child(div().text_sm().text_color(rgb(theme::palette().muted)).child(heading)),
                    ),
            )
            .child(actions)
    }

    fn nav_item(
        &self,
        id: &'static str,
        label: &'static str,
        view: View,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.view == view;
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .rounded_md()
            .text_sm()
            .cursor_pointer()
            .when(active, |element| {
                element
                    .bg(rgb(theme::palette().elevated))
                    .text_color(rgb(theme::palette().text))
                    .font_weight(FontWeight::MEDIUM)
            })
            .when(!active, |element| {
                let row_hover = theme::palette().row_hover;
                element
                    .text_color(rgb(theme::palette().muted))
                    .hover(move |style| style.bg(rgba(row_hover)))
            })
            .child(div().w(px(3.0)).h(px(16.0)).rounded_full().bg(if active {
                rgb(theme::palette().accent)
            } else {
                rgba(0xffffff00)
            }))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.view = view;
                cx.notify();
            }))
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> Div {
        let is_direct_mode = self.settings.config.mode == AppMode::DirectHci;
        let devices = if is_direct_mode {
            Vec::new()
        } else {
            self.state
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.devices.clone())
                .unwrap_or_default()
        };
        let direct_controllers = &self.direct_hci_snapshot.controllers;
        let sleeping_controllers: Vec<_> = if is_direct_mode {
            self.direct_hci_snapshot
                .paired_controllers
                .iter()
                .filter(|c| !c.connected)
                .collect()
        } else {
            Vec::new()
        };
        let mut list = div().flex().flex_col().gap_1().px_2();
        if devices.is_empty() && direct_controllers.is_empty() && sleeping_controllers.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(theme::palette().subtle))
                    .child("No controllers yet"),
            );
        }
        for controller in direct_controllers {
            let wake_text = self
                .direct_hci_snapshot
                .reconnect_ms_by_key
                .get(&controller.key)
                .map(|ms| format!("Woke in {ms} ms"))
                .unwrap_or_else(|| "Connected".into());
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .hover(|style| style.bg(rgb(theme::palette().elevated)))
                    .child(controller_glyph(controller.kind))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::palette().text))
                                    .child(controller.kind.label()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().subtle))
                                    .child(wake_text),
                            ),
                    )
                    .child(theme::dot(theme::palette().green)),
            );
        }
        for paired in sleeping_controllers {
            let kind = paired.kind.unwrap_or(ControllerKind::JoyConLeft);
            let label = paired.kind.map_or("Joy-Con", ControllerKind::label);
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .hover(|style| style.bg(rgb(theme::palette().elevated)))
                    .child(controller_glyph(kind))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::palette().text))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().subtle))
                                    .child("Sleeping"),
                            ),
                    )
                    .child(theme::dot(theme::palette().subtle)),
            );
        }
        for device in devices {
            let status_color = device_color(&device);
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .py_2()
                    .rounded_md()
                    .hover(|style| style.bg(rgb(theme::palette().elevated)))
                    .child(theme::side_glyph(device.side))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0()
                            .flex_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::palette().text))
                                    .child(device.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().subtle))
                                    .child(device_summary(&device)),
                            ),
                    )
                    .child(theme::dot(status_color)),
            );
        }
        let scanning = self.state.busy();
        let footer_color = if is_direct_mode {
            if self.direct_hci_snapshot.running && self.direct_hci_snapshot.ready {
                theme::palette().green
            } else {
                theme::palette().yellow
            }
        } else if scanning {
            theme::palette().yellow
        } else {
            theme::palette().green
        };
        let footer_label = if is_direct_mode {
            if self.direct_hci_snapshot.running && self.direct_hci_snapshot.ready {
                "Instant Wake active"
            } else {
                "Instant Wake (setup)"
            }
        } else if scanning {
            "Working..."
        } else if cfg!(target_os = "linux") {
            if self
                .state
                .snapshot
                .as_ref()
                .is_some_and(|s| s.bluez_fast_connectable == Some(true))
            {
                "BlueZ · Fast Wake"
            } else {
                "Linux BlueZ"
            }
        } else {
            "Windows Bluetooth"
        };
        div()
            .flex()
            .flex_col()
            .w(px(theme::SIDEBAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(theme::palette().sidebar))
            .border_r_1()
            .border_color(rgb(theme::palette().border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .py_4()
                    .bg(rgb(theme::palette().rail))
                    .border_b_1()
                    .border_color(rgb(theme::palette().border))
                    .child(
                        img(app_logo_image(theme::is_dark()))
                            .size(px(38.0))
                            .rounded_lg()
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .child("JoyPair"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().subtle))
                                    .child(if is_direct_mode {
                                        "Instant Wake"
                                    } else {
                                        "Joy-Con pairing"
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .py_3()
                    .child(self.nav_item("nav-controllers", "Controllers", View::Controllers, cx))
                    .child(self.nav_item("nav-settings", self.settings_nav_label(), View::Settings, cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_2()
                    .py_3()
                    .child(div().px_2().child(theme::section_label("CONTROLLERS")))
                    .child(list),
            )
            .child(
                div()
                    .mt_auto()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .border_t_1()
                    .border_color(rgb(theme::palette().border))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(theme::dot(footer_color))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().muted))
                                    .child(footer_label),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::palette().subtle))
                            .child(format!("JoyPair {}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
    }

    fn settings_nav_label(&self) -> &'static str {
        #[cfg(windows)]
        if self.updates.as_ref().is_some_and(updates::Updates::ready) {
            return "Settings · Update ready";
        }
        "Settings"
    }

    fn main(&self, cx: &mut Context<Self>) -> Div {
        let mut body: Vec<AnyElement> = Vec::new();
        let snapshot = self.state.snapshot.as_ref();

        match snapshot {
            None => {
                body.push(
                    theme::card()
                        .child(div().text_sm().text_color(rgb(theme::palette().muted)).child(
                            "Starting the Bluetooth worker. No connection has been confirmed.",
                        ))
                        .into_any_element(),
                );
            }
            Some(snapshot) if !snapshot.supported => {
                body.push(
                    theme::card()
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Pairing is available on Windows"),
                        )
                        .child(theme::muted(
                            "This build can draw its interface here, but Bluetooth pairing needs a Windows desktop. No controller results are simulated.",
                        ))
                        .into_any_element(),
                );
            }
            Some(snapshot) => {
                if !matches!(snapshot.adapter, AdapterState::On) {
                    let detail = match &snapshot.adapter {
                        AdapterState::Unknown(detail) => Some(if cfg!(target_os = "linux") {
                            format!("BlueZ radio query: {detail}")
                        } else {
                            format!("Windows radio query: {detail}")
                        }),
                        _ => None,
                    };
                    let mut banner = theme::card()
                        .border_color(rgb(theme::palette().yellow))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(theme::dot(theme::palette().yellow))
                                .child(
                                    div()
                                        .text_base()
                                        .font_weight(FontWeight::BOLD)
                                        .child(radio_heading(&snapshot.adapter)),
                                ),
                        )
                        .child(theme::muted(radio_guidance(&snapshot.adapter)));
                    if let Some(detail) = detail {
                        banner = banner.child(theme::muted(detail));
                    }
                    body.push(banner.into_any_element());
                }

                if let Some(secs) = snapshot.pairing_seconds_left {
                    body.push(
                        theme::card()
                            .border_color(rgb(theme::palette().accent))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child("Pairing new Joy-Con"),
                                    )
                                    .child(theme::badge(
                                        format!("{secs}s left"),
                                        theme::palette().accent,
                                    )),
                            )
                            .child(theme::muted(
                                "Hold the small SYNC button on the Joy-Con's rail until its lights cycle. JoyPair will automatically pair, bond, and connect any Joy-Con it finds.",
                            ))
                            .into_any_element(),
                    );
                } else if snapshot.scanning || snapshot.busy.is_some() || self.submitted {
                    let message = if snapshot.busy.is_some() {
                        if cfg!(target_os = "linux") {
                            "Updating controller via BlueZ..."
                        } else {
                            "Updating a controller. Follow any Windows consent prompt."
                        }
                    } else if snapshot.scanning {
                        "Looking for nearby Joy-Cons..."
                    } else {
                        "Starting the operation..."
                    };
                    body.push(
                        theme::card()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(theme::dot(theme::palette().accent))
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(rgb(theme::palette().muted))
                                            .child(message),
                                    ),
                            )
                            .into_any_element(),
                    );
                }

                if snapshot.auto_repair || snapshot.auto_pair_any {
                    body.push(self.automatic_status(snapshot).into_any_element());
                }
            }
        }

        if let Some(error) = self.state.error.clone() {
            body.push(
                theme::card()
                    .border_color(rgb(theme::palette().red))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::palette().red))
                                    .child("Operation needs attention"),
                            )
                            .child(theme::button(
                                "dismiss-error",
                                "Dismiss",
                                true,
                                theme::Tone::Secondary,
                                cx.listener(|this, _, _, cx| {
                                    this.state.error = None;
                                    cx.notify();
                                }),
                            ))
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme::palette().text))
                            .child(error),
                    )
                    .child(theme::muted(
                        "Check that Bluetooth is on and the controller is awake. Put it in SYNC mode before pairing, then scan again.",
                    ))
                    .into_any_element(),
            );
        }

        if let Some(notice) = self.state.notice.clone() {
            body.push(
                div()
                    .text_sm()
                    .text_color(rgb(theme::palette().muted))
                    .child(notice)
                    .into_any_element(),
            );
        }

        #[cfg(target_os = "linux")]
        if !self.state.bluez_bonds_to_repair.is_empty() {
            let message = if self.state.bluez_bonds_to_repair.len() == 1 {
                "A Joy-Con was moved to Instant Wake and its old BlueZ pairing was removed."
            } else {
                "Joy-Cons were moved to Instant Wake and their old BlueZ pairings were removed."
            };
            body.push(
                theme::card()
                    .child(theme::muted(message))
                    .child(theme::muted("Click + Pair Joy-Con and hold SYNC on each Joy-Con you want to use with BlueZ."))
                    .into_any_element(),
            );
        }

        let devices = snapshot
            .map(|snapshot| snapshot.devices.clone())
            .unwrap_or_default();
        if snapshot.is_some_and(|snapshot| snapshot.supported) && devices.is_empty() {
            body.push(empty_state().into_any_element());
        } else if !devices.is_empty() {
            body.push(
                div()
                    .pt_1()
                    .child(theme::section_label("DISCOVERED"))
                    .into_any_element(),
            );
            for device in devices {
                body.push(self.controller_card(&device, cx).into_any_element());
            }
        }

        if self.input_snapshot.monitoring && !self.input_snapshot.controllers.is_empty() {
            body.push(
                div()
                    .pt_1()
                    .child(theme::section_label("LIVE INPUT"))
                    .into_any_element(),
            );
            for controller in &self.input_snapshot.controllers {
                body.push(
                    self.input_controller_card(controller, None, cx)
                        .into_any_element(),
                );
            }
        } else if cfg!(target_os = "linux")
            && self.input_snapshot.monitoring
            && let Some(err) = self
                .input_snapshot
                .error
                .as_deref()
                .filter(|e| e.contains("hidraw"))
        {
            let busy = self.direct_hci_snapshot.driver_busy;
            body.push(
                theme::card()
                    .border_color(rgb(theme::palette().yellow))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child("Nintendo hidraw access needed for live input"),
                                    )
                                    .child(theme::muted(err.to_string())),
                            )
                            .child(theme::button(
                                "controllers-enable-hidraw",
                                "Enable access (Polkit)...",
                                !busy,
                                theme::Tone::Secondary,
                                cx.listener(|this, _, _, cx| {
                                    this.direct_hci.setup_linux_virtual_devices();
                                    cx.notify();
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        if cfg!(target_os = "linux")
            && snapshot.is_some_and(|s| s.bluez_fast_connectable == Some(false))
        {
            let busy = self.direct_hci_snapshot.driver_busy;
            body.push(
                theme::card()
                    .border_color(rgb(theme::palette().accent))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child("Enable normal-button wake (Fast Page Scan)"),
                                    )
                                    .child(theme::muted(
                                        "Your Bluetooth adapter supports Interlaced Fast Page Scan (fast-connectable), which lets sleeping Joy-Cons wake on a normal button press while keeping all other Bluetooth devices working.",
                                    )),
                            )
                            .child(theme::button(
                                "controllers-enable-fast-wake",
                                "Enable Fast Wake (Polkit)...",
                                !busy,
                                theme::Tone::Primary,
                                cx.listener(|this, _, _, cx| {
                                    this.direct_hci.setup_linux_virtual_devices();
                                    cx.notify();
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        let show_direct_promo =
            !cfg!(target_os = "linux") || self.direct_hci_snapshot.adapters.len() >= 2;
        if show_direct_promo {
            body.push(
                theme::card()
                    .border_color(rgb(if cfg!(target_os = "linux") {
                        theme::palette().accent
                    } else {
                        theme::palette().border
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child(if cfg!(target_os = "linux") {
                                                "Second Bluetooth adapter detected (Instant Wake recommended)"
                                            } else {
                                                "Want instant button-press wake without SYNC?"
                                            }),
                                    )
                                    .child(theme::muted(if cfg!(target_os = "linux") {
                                        "You have 2+ Bluetooth adapters, so you can dedicate your spare dongle to Instant Wake (Direct HCI) for ~270 ms wakes, Sleep-on-Quit, and /dev/uhid Native Joy-Con passthrough without touching your main BlueZ radio."
                                    } else {
                                        "Instant Wake Mode uses a dedicated USB Bluetooth dongle (or WinUSB) so Joy-Cons reconnect in ~270 ms automatically."
                                    })),
                            )
                            .child(theme::button(
                                "promo-instant-wake",
                                if cfg!(target_os = "linux") {
                                    "Switch to Instant Wake"
                                } else {
                                    "Try Instant Wake"
                                },
                                true,
                                theme::Tone::Primary,
                                cx.listener(|this, _, _, cx| {
                                    this.set_app_mode(AppMode::DirectHci, cx);
                                }),
                            )),
                    )
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .child(self.header(cx))
            .child(
                div()
                    .id("joypair-content")
                    .flex()
                    .flex_col()
                    .items_center()
                    .flex_1()
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_y_scroll()
                    .p_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .gap_4()
                            .w_full()
                            .max_w(px(theme::CONTENT_MAX_WIDTH))
                            .children(body),
                    ),
            )
    }

    fn automatic_status(&self, snapshot: &Snapshot) -> Div {
        let phase = &snapshot.auto_repair_phase;
        let title = settings::phase_title(phase);
        let detail = settings::phase_detail(phase, snapshot.auto_repair, snapshot.auto_pair_any);
        let accent = if settings::phase_spinning(phase) {
            theme::palette().accent
        } else {
            theme::palette().green
        };
        theme::card()
            .border_color(rgb(accent))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .child("Automatic behavior"),
                    )
                    .child(theme::badge(title, accent)),
            )
            .child(div().text_base().text_color(rgb(theme::palette().text)).child(detail))
    }

    fn controller_card(&self, device: &Device, cx: &mut Context<Self>) -> Div {
        let snapshot = self.state.snapshot.as_ref();
        #[cfg(not(target_os = "linux"))]
        let manual_visible =
            snapshot.is_none_or(|snapshot| settings::manual_pair_visible(snapshot, device));
        let pairing_label =
            snapshot.and_then(|snapshot| settings::pairing_mode_label(snapshot, device));
        let controls = self.controls_enabled();
        let (link, link_color) = match device.bluetooth_connected {
            Some(true) => ("Connected", theme::palette().green),
            Some(false) => ("Not connected", theme::palette().subtle),
            None => ("Link unknown", theme::palette().yellow),
        };
        let side_name = match device.side {
            Side::Left => "Left controller",
            Side::Right => "Right controller",
        };
        #[cfg(not(target_os = "linux"))]
        let pair_id = device.id.clone();
        let remove_device = device.clone();

        let mut card = theme::card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(theme::side_glyph(device.side))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .flex_1()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::BOLD)
                                    .child(device.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().subtle))
                                    .child(side_name),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(theme::dot(device_color(device)))
                            .child(div().text_sm().text_color(rgb(link_color)).child(link)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(theme::badge(
                        if device.paired {
                            "Paired"
                        } else {
                            "Not paired"
                        },
                        if device.paired {
                            theme::palette().accent
                        } else {
                            theme::palette().subtle
                        },
                    ))
                    .child(theme::badge(
                        match device.hid_status {
                            HidStatus::Available => "HID available",
                            HidStatus::Unavailable => "HID unavailable",
                            HidStatus::Unknown => "HID unknown",
                        },
                        match device.hid_status {
                            HidStatus::Available => theme::palette().green,
                            HidStatus::Unavailable => theme::palette().subtle,
                            HidStatus::Unknown => theme::palette().yellow,
                        },
                    )),
            );

        if let Some(label) = pairing_label {
            card = card.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::palette().accent))
                    .child(label),
            );
        }

        let mut actions = div().flex().items_center().flex_wrap().gap_2();
        #[cfg(not(target_os = "linux"))]
        if manual_visible && !device.paired {
            actions = actions.child(theme::button(
                format!("pair-{}", device.id),
                "Pair",
                controls && device.can_pair,
                theme::Tone::Primary,
                cx.listener(move |this, _, _, cx| {
                    this.submit(Command::Pair(pair_id.clone()), cx);
                }),
            ));
        }
        if device.paired {
            actions = actions.child(theme::button(
                format!("remove-{}", device.id),
                "Remove...",
                controls,
                theme::Tone::Danger,
                cx.listener(move |this, _, _, cx| {
                    this.state.pending_removal = Some(remove_device.clone());
                    cx.notify();
                }),
            ));
        }
        let disconnect_id = device.id.clone();
        if cfg!(target_os = "linux") {
            if device.paired {
                let connected = device.bluetooth_connected == Some(true);
                actions = actions.child(theme::button(
                    format!("disconnect-{}", device.id),
                    "Disconnect",
                    controls && connected,
                    theme::Tone::Secondary,
                    cx.listener(move |this, _, _, cx| {
                        this.submit(Command::Disconnect(disconnect_id.clone()), cx);
                    }),
                ));
            }
        } else {
            actions = actions
                .child(theme::button(
                    format!("connect-{}", device.id),
                    "Connect",
                    false,
                    theme::Tone::Secondary,
                    |_, _, _| {},
                ))
                .child(theme::button(
                    format!("disconnect-{}", device.id),
                    "Disconnect",
                    false,
                    theme::Tone::Secondary,
                    |_, _, _| {},
                ));
        }
        if !cfg!(target_os = "linux") || device.paired {
            card = card.child(actions);
        }

        if device.paired && device.bluetooth_connected != Some(true) {
            let hint = if cfg!(target_os = "linux")
                && snapshot.is_some_and(|s| s.bluez_fast_connectable == Some(true))
            {
                "Sleeping. Press any button on this Joy-Con to wake it (Fast Page Scan active)."
            } else {
                RECONNECT_HINT
            };
            card = card.child(theme::muted(hint));
        }
        card
    }

    #[allow(dead_code)]
    fn input_header(&self, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.input_snapshot;
        let (heading, color) = if !snapshot.supported {
            ("Windows required", theme::palette().yellow)
        } else if !snapshot.monitoring {
            ("Input monitoring is off", theme::palette().subtle)
        } else if snapshot.controllers.is_empty() {
            ("Waiting for a controller", theme::palette().yellow)
        } else {
            ("HID input is live", theme::palette().green)
        };
        let rescan_enabled = snapshot.supported && snapshot.monitoring;
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_4()
            .px_6()
            .py_4()
            .border_b_1()
            .border_color(rgb(theme::palette().border))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .child("Controller input"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(theme::dot(color))
                            .child(div().text_sm().text_color(rgb(theme::palette().muted)).child(heading)),
                    ),
            )
            .child(theme::button(
                "input-rescan",
                "Rescan",
                rescan_enabled,
                theme::Tone::Secondary,
                cx.listener(|this, _, _, cx| {
                    if this.preview_mode {
                        this.state.notice =
                            Some("Design preview: no input device was rescanned.".into());
                    } else {
                        this.input.rescan();
                    }
                    cx.notify();
                }),
            ))
    }

    #[allow(dead_code)]
    fn input_main(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .child(self.input_header(cx))
            .child(
                div()
                    .id("joypair-input-content")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_6()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_4()
                            .w_full()
                            .max_w(px(theme::CONTENT_MAX_WIDTH))
                            .mx_auto()
                            .children(self.input_body(cx)),
                    ),
            )
    }

    #[allow(dead_code)]
    fn input_body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut body: Vec<AnyElement> = Vec::new();
        let snapshot = &self.input_snapshot;
        if !snapshot.supported {
            body.push(
                theme::card()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Input monitoring is available on Windows"),
                    )
                    .child(theme::muted(
                        "This build can open its interface, but HID input and virtual gamepads need Windows 11. Pairing remains Windows-only too.",
                    ))
                    .into_any_element(),
            );
            return body;
        }

        body.push(
            theme::card()
                .border_color(rgb(theme::palette().yellow))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(theme::dot(theme::palette().yellow))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .child("Optional compatibility layer"),
                        ),
                )
                .child(theme::muted(
                    "JoyPair's input layer is off by default. Steam Input, recent SDL, and native game controller support often already handle Joy-Cons. Use this for games that only accept XInput, and turn it off if a game sees duplicate input.",
                ))
                .into_any_element(),
        );

        if !snapshot.monitoring {
            body.push(
                theme::card()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child("No controller input is being read"),
                    )
                    .child(theme::muted(
                        "Turn on Read controller input below to decode HID reports. JoyPair does not open controller input devices while monitoring is off.",
                    ))
                    .into_any_element(),
            );
        } else if snapshot.controllers.is_empty() {
            body.push(
                theme::card()
                    .items_center()
                    .py_8()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .child("Waiting for a HID controller"),
                    )
                    .child(theme::muted(
                        "Connect a Joy-Con (L), Joy-Con (R), or Pro Controller over Bluetooth or USB. Input reports appear here at controller rate.",
                    ))
                    .into_any_element(),
            );
        } else {
            body.push(
                div()
                    .pt_1()
                    .child(theme::section_label("CONNECTED"))
                    .into_any_element(),
            );
            for controller in &snapshot.controllers {
                body.push(
                    self.input_controller_card(controller, None, cx)
                        .into_any_element(),
                );
            }
        }

        if let Some(error) = &snapshot.error
            && !error.starts_with("ViGEmBus isn't available")
        {
            body.push(
                theme::card()
                    .border_color(rgb(theme::palette().red))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(theme::palette().red))
                            .child("Input needs attention"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme::palette().text))
                            .child(error.clone()),
                    )
                    .into_any_element(),
            );
        } else if let Some(notice) = &snapshot.notice {
            body.push(
                div()
                    .text_sm()
                    .text_color(rgb(theme::palette().muted))
                    .child(notice.clone())
                    .into_any_element(),
            );
        }

        body.push(self.input_settings_card(cx).into_any_element());
        body
    }

    fn input_controller_card(
        &self,
        controller: &ControllerInput,
        wake_ms: Option<u32>,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = self.expanded_input_cards.contains(&controller.key);
        let key_for_toggle = controller.key.clone();
        let subtitle = match wake_ms {
            Some(ms) => format!("Connected · woke in {ms} ms"),
            None => format!("Connected via {}", controller.link.label()),
        };

        let mut card = theme::card().child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(controller_glyph(controller.kind))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_base()
                                .font_weight(FontWeight::BOLD)
                                .child(controller.kind.label()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::palette().subtle))
                                .child(subtitle),
                        ),
                )
                .child(battery_bar(controller.battery, controller.charging))
                .child(theme::button(
                    format!("toggle-input-{}", controller.key),
                    if expanded {
                        "Hide tester"
                    } else {
                        "Test inputs"
                    },
                    true,
                    theme::Tone::Secondary,
                    cx.listener(move |this, _, _, cx| {
                        if !this.expanded_input_cards.remove(&key_for_toggle) {
                            this.expanded_input_cards.insert(key_for_toggle.clone());
                        }
                        cx.notify();
                    }),
                )),
        );

        if expanded {
            let mut details = div()
                .flex()
                .flex_col()
                .gap_3()
                .pt_3()
                .mt_1()
                .border_t_1()
                .border_color(rgb(theme::palette().border));

            let mut sticks = div().flex().items_start().gap_4();
            match controller.kind {
                ControllerKind::JoyConLeft => {
                    sticks = sticks.child(stick_pad("Left stick", controller.left_stick));
                }
                ControllerKind::JoyConRight => {
                    sticks = sticks.child(stick_pad("Right stick", controller.right_stick));
                }
                ControllerKind::ProController => {
                    sticks = sticks
                        .child(stick_pad("Left stick", controller.left_stick))
                        .child(stick_pad("Right stick", controller.right_stick));
                }
            }
            details = details.child(sticks);

            let chips = button_chips(controller);
            details = details.child(
                div().flex().flex_wrap().gap_1().children(
                    chips
                        .into_iter()
                        .map(|(label, pressed)| button_chip(label, pressed)),
                ),
            );

            if let Some(imu) = controller.imu {
                details = details.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::palette().subtle))
                        .child(format!(
                            "Gyro {:?}  Accel {:?}  (raw)",
                            imu.gyro, imu.accel
                        )),
                );
            }
            card = card.child(details);
        }

        card
    }

    #[allow(dead_code)]
    fn input_settings_card(&self, cx: &mut Context<Self>) -> Div {
        let snapshot = &self.input_snapshot;
        let supported = snapshot.supported;
        let monitoring = self.settings.config.input_monitoring;
        let virtual_gamepad = self.settings.config.virtual_gamepad;
        let merge = self.settings.config.merge_joycons;
        let swap = self.settings.config.swap_ab_xy;
        let mut card = theme::card()
            .child(theme::section_label("INPUT & GAMEPAD"))
            .child(theme::toggle(
                "toggle-input-monitoring",
                "Read controller input",
                "Decodes HID reports, battery, sticks, buttons and raw IMU data. Off by default.",
                monitoring,
                supported,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.monitoring = !next.monitoring;
                    if !next.monitoring {
                        next.virtual_gamepad = false;
                    }
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-virtual-gamepad",
                "Virtual Xbox 360 controller",
                "Creates an XInput gamepad through ViGEmBus. Only needed for games that don't understand Joy-Con input.",
                virtual_gamepad,
                supported,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.virtual_gamepad = !next.virtual_gamepad;
                    if next.virtual_gamepad {
                        next.monitoring = true;
                    }
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-merge-joycons",
                "Merge Joy-Cons into one gamepad",
                "Presents a left and right Joy-Con as one Xbox controller. Turn off for two separate pads.",
                merge,
                supported && virtual_gamepad,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.merge_joycons = !next.merge_joycons;
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-swap-abxy",
                "Swap A/B and X/Y",
                "Off keeps physical positions (Nintendo B becomes Xbox A). On keeps the printed labels.",
                swap,
                supported && virtual_gamepad,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.swap_ab_xy = !next.swap_ab_xy;
                    this.apply_input_settings(next, cx);
                }),
            ));

        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(theme::dot(if snapshot.driver_available {
                    theme::palette().green
                } else {
                    theme::palette().yellow
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::palette().muted))
                        .child(if snapshot.driver_available {
                            "ViGEmBus detected. Virtual controllers can be created."
                        } else {
                            "ViGEmBus is not installed. Pairing and input monitoring still work; virtual controllers need the driver."
                        }),
                ),
        );
        if !snapshot.outputs.is_empty() {
            card = card.child(div().flex().flex_wrap().gap_2().children(
                snapshot.outputs.iter().map(|output| {
                    theme::badge(
                        format!(
                            "{}: {}",
                            output.label,
                            if output.plugged {
                                "plugged in"
                            } else {
                                "not plugged in"
                            }
                        ),
                        if output.plugged {
                            theme::palette().green
                        } else {
                            theme::palette().subtle
                        },
                    )
                }),
            ));
        }
        if let Some(error) = &snapshot.error
            && error.starts_with("ViGEmBus isn't available")
        {
            card = card.child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::palette().yellow))
                    .child(error.clone()),
            );
        }
        card.child(theme::muted(
            "Keep this off for Steam Input, recent SDL, and native controller backends unless the game cannot see the controller. A virtual pad on top of a working backend can duplicate input.",
        ))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::palette().subtle))
                .child("Input and XInput behavior is inspired by BetterJoy by David Khachaturov (MIT). JoyPair is not affiliated with BetterJoy. DSU motion, rumble, and key remapping are not implemented yet."),
        )
    }

    fn settings_card(&self, cx: &mut Context<Self>) -> Div {
        let supported = self.state.supported() && self.settings.initial_sent;
        let unpair = self.settings.config.auto_repair;
        let auto_pair = self.settings.config.auto_pair_any;
        let mut card = theme::card()
            .child(theme::section_label("AUTOMATIC"))
            .child(theme::toggle(
                "toggle-unpair",
                "Unpair when a controller disconnects",
                settings::UNPAIR_DESCRIPTION,
                unpair,
                supported,
                cx.listener(|this, _, _, cx| {
                    let next = !this.settings.config.auto_repair;
                    if let Some(value) = this.settings.request_unpair(next) {
                        this.apply_unpair(value, cx);
                    } else {
                        cx.notify();
                    }
                }),
            ))
            .child(theme::toggle(
                "toggle-auto-pair",
                "Automatically pair any discovered Joy-Con",
                settings::AUTO_PAIR_DESCRIPTION,
                auto_pair,
                supported,
                cx.listener(|this, _, _, cx| {
                    let next = !this.settings.config.auto_pair_any;
                    this.apply_auto_pair(next, cx);
                }),
            ))
            .child(theme::muted(settings::AUTO_PAIR_NOTE));
        if let Some(snapshot) = &self.state.snapshot
            && supported
            && (snapshot.auto_repair != unpair || snapshot.auto_pair_any != auto_pair)
        {
            card = card.child(theme::muted(
                "Applying the saved settings to the Bluetooth worker...",
            ));
        }
        card.child(
            div()
                .text_xs()
                .text_color(rgb(theme::palette().subtle))
                .child(settings::SETTINGS_PATH),
        )
    }

    fn details(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.state.details_open;
        let header = div()
            .id("details-toggle")
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .text_sm()
            .text_color(rgb(theme::palette().accent))
            .child(if open {
                "Hide connection details"
            } else {
                "Connection details"
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.details_open = !this.state.details_open;
                cx.notify();
            }));
        let mut column = div().flex().flex_col().gap_2().child(header);
        if open {
            column = column.child(
                theme::card()
                    .child(theme::section_label("WHY RECONNECT IS MANUAL"))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme::palette().muted))
                            .child(CONNECTION_REASON),
                    )
                    .child(theme::section_label("WHAT THE BADGES MEAN"))
                    .child(theme::muted(if cfg!(target_os = "linux") {
                        "Pairing is a saved BlueZ record, not proof of a live connection. A Bluetooth link is separate from HID availability (/dev/hidraw), and HID availability is not proof that input reports are being read."
                    } else {
                        "Pairing is a saved Windows record, not proof of a live connection. A Bluetooth link is separate from HID availability, and HID availability is not proof that input reports are being read."
                    }))
                    .child(theme::muted(if cfg!(target_os = "linux") {
                        "BlueZ must bond the Joy-Con before hid-nintendo attaches. Unexpected PIN requests are never guessed or bypassed."
                    } else {
                        "Windows may ask for pairing consent. Unexpected PIN ceremonies are never guessed or bypassed."
                    })),
            );
        }
        column
    }

    fn overlay(&self, card: Div) -> impl IntoElement {
        div()
            .id("modal-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .bg(rgba(theme::palette().scrim))
            .on_click(|_, _, _| {})
            .child(card)
    }

    fn removal_modal(&self, device: &Device, cx: &mut Context<Self>) -> Div {
        let id = device.id.clone();
        let name = device.name.clone();
        let side = device.side;
        theme::modal(440.0)
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child("Remove this controller?"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(theme::side_glyph(side))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child(format!("{name} (Joy-Con {})", side_letter(side))),
                    ),
            )
            .child(theme::muted(if cfg!(target_os = "linux") {
                "This removes this controller's BlueZ Bluetooth pairing. You will need to pair it again to use it."
            } else {
                "This removes this controller's Windows Bluetooth pairing. You will need to pair it again to use it. It is not a reconnect or disconnect workaround."
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::palette().subtle))
                    .child(format!("Device identifier: {id}")),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(theme::button(
                        "cancel-removal",
                        "Cancel",
                        true,
                        theme::Tone::Secondary,
                        cx.listener(|this, _, _, cx| {
                            this.state.pending_removal = None;
                            cx.notify();
                        }),
                    ))
                    .child(theme::button(
                        "confirm-removal",
                        "Remove controller",
                        true,
                        theme::Tone::Danger,
                        {
                            let id = id.clone();
                            cx.listener(move |this, _, _, cx| {
                                this.state.pending_removal = None;
                                this.submit(Command::Unpair(id.clone()), cx);
                            })
                        },
                    )),
            )
    }

    fn unpair_confirmation_modal(&self, cx: &mut Context<Self>) -> Div {
        theme::modal(480.0)
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child("Turn on immediate unpairing?"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(theme::palette().yellow))
                    .child(settings::UNPAIR_WARNING),
            )
            .child(theme::muted(settings::UNPAIR_STARTUP_WARNING))
            .child(theme::muted(
                "This is the behavior that makes a sleeping controller pairable again with SYNC. It is off by default.",
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(theme::button(
                        "cancel-unpair",
                        "Cancel",
                        true,
                        theme::Tone::Secondary,
                        cx.listener(|this, _, _, cx| {
                            this.settings.cancel();
                            cx.notify();
                        }),
                    ))
                    .child(theme::button(
                        "confirm-unpair",
                        "Enable unpairing",
                        true,
                        theme::Tone::Primary,
                        cx.listener(|this, _, _, cx| {
                            if let Some(value) = this.settings.confirm_unpair() {
                                this.apply_unpair(value, cx);
                            } else {
                                cx.notify();
                            }
                        }),
                    )),
            )
    }
}

impl Render for PairingApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = theme::resolve_is_dark(self.settings.config.theme, window.appearance());
        theme::set_active(is_dark);
        sync_windows_titlebar_theme(is_dark);
        let mut root = div()
            .relative()
            .flex()
            .size_full()
            .bg(rgb(theme::palette().content))
            .text_color(rgb(theme::palette().text))
            .child(self.sidebar(cx))
            .child(match self.view {
                View::Controllers => match self.settings.config.mode {
                    AppMode::DirectHci => self.direct_controllers_main(cx),
                    AppMode::WindowsBluetooth => self.main(cx),
                },
                View::Settings => self.settings_main(cx),
            });

        if let Some(device) = self.state.pending_removal.clone() {
            root = root.child(self.overlay(self.removal_modal(&device, cx)));
        }
        if self.settings.await_unpair_confirmation {
            root = root.child(self.overlay(self.unpair_confirmation_modal(cx)));
        }
        if let Some(adapter) = self.pending_direct_bind.clone() {
            root = root.child(self.overlay(self.direct_bind_modal(&adapter, cx)));
        }
        root
    }
}

fn controller_glyph(kind: ControllerKind) -> Div {
    match kind {
        ControllerKind::JoyConLeft => theme::side_glyph(Side::Left),
        ControllerKind::JoyConRight => theme::side_glyph(Side::Right),
        ControllerKind::ProController => div()
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(px(36.0))
            .rounded_md()
            .bg(rgba((theme::palette().accent << 8) | 0x2e))
            .border_1()
            .border_color(rgba((theme::palette().accent << 8) | 0x66))
            .text_color(rgb(theme::palette().accent))
            .font_weight(FontWeight::BOLD)
            .child("P"),
    }
}

fn battery_bar(level: u8, charging: bool) -> Div {
    let color = if level >= 6 {
        theme::palette().green
    } else if level >= 4 {
        theme::palette().yellow
    } else {
        theme::palette().red
    };
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .whitespace_nowrap()
        .gap_2()
        .child(div().flex().gap_0p5().children((0..4).map(move |index| {
            let filled = level > index * 2;
            div().w(px(9.0)).h(px(7.0)).rounded_sm().bg(if filled {
                rgb(color)
            } else {
                rgb(theme::palette().border)
            })
        })))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::palette().subtle))
                .child(format!(
                    "{level}/8{}",
                    if charging { " charging" } else { "" }
                )),
        )
}

fn stick_pad(label: &'static str, stick: Stick) -> Div {
    const SIZE: f32 = 84.0;
    const KNOB: f32 = 14.0;
    let travel = SIZE - KNOB;
    let left = ((stick.x.clamp(-1.0, 1.0) + 1.0) / 2.0) * travel;
    let top = ((1.0 - stick.y.clamp(-1.0, 1.0)) / 2.0) * travel;
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .child(
            div()
                .relative()
                .size(px(SIZE))
                .rounded_lg()
                .bg(rgb(theme::palette().rail))
                .border_1()
                .border_color(rgb(theme::palette().border))
                .child(
                    div()
                        .absolute()
                        .left(px(SIZE / 2.0))
                        .top(px(8.0))
                        .w(px(1.0))
                        .h(px(SIZE - 16.0))
                        .bg(rgba(theme::palette().crosshair)),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(SIZE / 2.0))
                        .left(px(8.0))
                        .h(px(1.0))
                        .w(px(SIZE - 16.0))
                        .bg(rgba(theme::palette().crosshair)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .size(px(KNOB))
                        .rounded_full()
                        .bg(rgb(theme::palette().accent)),
                ),
        )
        .child(div().text_xs().text_color(rgb(theme::palette().subtle)).child(label))
}

fn button_chip(label: &'static str, pressed: bool) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .min_w(px(32.0))
        .px_2()
        .py_0p5()
        .rounded_sm()
        .bg(if pressed {
            rgb(theme::palette().accent)
        } else {
            rgb(theme::palette().elevated)
        })
        .text_xs()
        .text_color(rgb(if pressed { theme::palette().white } else { theme::palette().subtle }))
        .child(label)
}

fn button_chips(controller: &ControllerInput) -> Vec<(&'static str, bool)> {
    let buttons = &controller.buttons;
    let mut chips = Vec::new();
    match controller.kind {
        ControllerKind::JoyConLeft => {
            chips.extend([
                ("Up", buttons.dpad_up),
                ("Down", buttons.dpad_down),
                ("Left", buttons.dpad_left),
                ("Right", buttons.dpad_right),
                ("L", buttons.l),
                ("ZL", buttons.zl),
                ("SL", buttons.sl),
                ("SR", buttons.sr),
                ("-", buttons.minus),
                ("L3", buttons.stick_left),
            ]);
        }
        ControllerKind::JoyConRight => {
            chips.extend([
                ("A", buttons.a),
                ("B", buttons.b),
                ("X", buttons.x),
                ("Y", buttons.y),
                ("R", buttons.r),
                ("ZR", buttons.zr),
                ("SL", buttons.sl),
                ("SR", buttons.sr),
                ("+", buttons.plus),
                ("Home", buttons.home),
                ("Capture", buttons.capture),
                ("R3", buttons.stick_right),
            ]);
        }
        ControllerKind::ProController => {
            chips.extend([
                ("A", buttons.a),
                ("B", buttons.b),
                ("X", buttons.x),
                ("Y", buttons.y),
                ("Up", buttons.dpad_up),
                ("Down", buttons.dpad_down),
                ("Left", buttons.dpad_left),
                ("Right", buttons.dpad_right),
                ("L", buttons.l),
                ("ZL", buttons.zl),
                ("R", buttons.r),
                ("ZR", buttons.zr),
                ("-", buttons.minus),
                ("+", buttons.plus),
                ("Home", buttons.home),
                ("Capture", buttons.capture),
                ("L3", buttons.stick_left),
                ("R3", buttons.stick_right),
            ]);
        }
    }
    chips
}

fn empty_state() -> Div {
    theme::card()
        .items_center()
        .py_8()
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(54.0))
                        .h(px(78.0))
                        .rounded_full()
                        .bg(rgba((theme::palette().left << 8) | 0x2e))
                        .border_1()
                        .border_color(rgba((theme::palette().left << 8) | 0x66))
                        .text_color(rgb(theme::palette().left))
                        .font_weight(FontWeight::BOLD)
                        .child("L"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(54.0))
                        .h(px(78.0))
                        .rounded_full()
                        .bg(rgba((theme::palette().right << 8) | 0x2e))
                        .border_1()
                        .border_color(rgba((theme::palette().right << 8) | 0x66))
                        .text_color(rgb(theme::palette().right))
                        .font_weight(FontWeight::BOLD)
                        .child("R"),
                ),
        )
        .child(
            div()
                .text_base()
                .font_weight(FontWeight::BOLD)
                .child("Your Joy-Cons will appear here"),
        )
        .child(
            div()
                .text_sm()
                .text_color(rgb(theme::palette().muted))
                .child(if cfg!(target_os = "linux") {
                    "Click + Pair Joy-Con above, then hold the rail's SYNC button until the lights cycle."
                } else {
                    "Hold the rail's SYNC button until the lights cycle, then select Scan."
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::palette().subtle))
                .child("Saved pairings can stay visible while a controller is off."),
        )
}

fn radio_heading(adapter: &AdapterState) -> &'static str {
    match adapter {
        AdapterState::Checking => "Checking Bluetooth radio...",
        AdapterState::On => "Bluetooth is on",
        AdapterState::Off => "Bluetooth is off",
        AdapterState::Disabled => "Bluetooth is disabled",
        AdapterState::Unavailable => "Bluetooth adapter unavailable",
        AdapterState::Unknown(_) => "Bluetooth radio state unknown",
    }
}

fn radio_guidance(adapter: &AdapterState) -> &'static str {
    #[cfg(target_os = "linux")]
    match adapter {
        AdapterState::Checking => {
            "Waiting for BlueZ radio information. Pair and Remove stay disabled until Bluetooth is confirmed on."
        }
        AdapterState::On => {
            "Radio enabled. Pairing, the Bluetooth link, and HID availability are tracked separately."
        }
        AdapterState::Off => {
            "Turn on Bluetooth in KDE System Settings (or your desktop tray). JoyPair will detect it automatically and won't turn Bluetooth on for you."
        }
        AdapterState::Disabled => {
            "Check your hardware wireless switch, airplane mode, or `rfkill` block state. Enable Bluetooth and JoyPair will detect it automatically."
        }
        AdapterState::Unavailable => {
            "BlueZ has not exposed a Bluetooth radio (check bluetooth.service and your adapter). This doesn't prove the computer has no Bluetooth hardware."
        }
        AdapterState::Unknown(_) => {
            "JoyPair couldn't confirm whether Bluetooth is on. Check KDE Bluetooth settings or `bluetooth.service`."
        }
    }
    #[cfg(not(target_os = "linux"))]
    match adapter {
        AdapterState::Checking => {
            "Waiting for Windows radio information. Pair and Remove stay disabled until Bluetooth is confirmed on."
        }
        AdapterState::On => {
            "Radio enabled. Pairing, the Bluetooth link and HID availability are still separate states."
        }
        AdapterState::Off => {
            "Turn on Bluetooth in Windows Quick Settings or Settings, then select Scan to recheck. JoyPair won't turn it on for you."
        }
        AdapterState::Disabled => {
            "Check your hardware wireless switch, airplane mode, and Windows or organization radio policy. Enable Bluetooth, then select Scan to recheck."
        }
        AdapterState::Unavailable => {
            "Windows has not exposed a Bluetooth radio. Check the adapter and its driver, then select Scan to recheck. This doesn't prove the computer has no Bluetooth hardware."
        }
        AdapterState::Unknown(_) => {
            "JoyPair couldn't confirm whether Bluetooth is on. Check Windows Bluetooth settings, then select Scan to recheck. Pair and Remove stay disabled until the radio is confirmed on."
        }
    }
}

fn side_letter(side: Side) -> &'static str {
    match side {
        Side::Left => "L",
        Side::Right => "R",
    }
}

fn device_color(device: &Device) -> u32 {
    if device.bluetooth_connected == Some(true) || device.hid_status == HidStatus::Available {
        theme::palette().green
    } else if device.bluetooth_connected.is_none() {
        theme::palette().yellow
    } else {
        theme::palette().subtle
    }
}

fn device_summary(device: &Device) -> String {
    if device.bluetooth_connected == Some(true) {
        "Connected".into()
    } else if device.hid_status == HidStatus::Available {
        "HID available".into()
    } else if device.paired {
        "Paired, not connected".into()
    } else if device.can_pair {
        "In pairing mode".into()
    } else {
        "Not paired".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::HidStatus;

    fn device(id: &str) -> Device {
        Device {
            id: id.into(),
            name: "Joy-Con (L)".into(),
            side: Side::Left,
            paired: true,
            can_pair: true,
            bluetooth_connected: None,
            hid_status: HidStatus::Unavailable,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn bluez_repair_message_tracks_only_removed_bonds_until_they_are_paired_again() {
        let mut state = ViewState::default();
        assert!(state.bluez_bonds_to_repair.is_empty());

        state.apply(Event::BluezBondRemoved("020000000001".into()));
        state.apply(Event::BluezBondRemoved("020000000002".into()));
        let mut left = device("/org/bluez/hci0/dev_02_00_00_00_00_01");
        left.paired = false;
        state.apply(Event::Snapshot(Snapshot {
            devices: vec![left, device("/org/bluez/hci0/dev_02_00_00_00_00_03")],
            ..Snapshot::default()
        }));
        assert_eq!(state.bluez_bonds_to_repair.len(), 2);

        state.apply(Event::Snapshot(Snapshot {
            devices: vec![device("/org/bluez/hci0/dev_02_00_00_00_00_01")],
            ..Snapshot::default()
        }));
        assert_eq!(state.bluez_bonds_to_repair.len(), 1);
        state.apply(Event::Snapshot(Snapshot {
            devices: vec![device("/org/bluez/hci1/dev_02_00_00_00_00_02")],
            ..Snapshot::default()
        }));
        assert!(state.bluez_bonds_to_repair.is_empty());
    }

    #[test]
    fn discovery_does_not_block_controller_actions_but_mutation_does() {
        let mut state = ViewState {
            snapshot: Some(Snapshot {
                supported: true,
                scanning: true,
                busy: None,
                devices: vec![],
                adapter: AdapterState::On,
                ..Snapshot::default()
            }),
            ..Default::default()
        };
        assert!(state.controls_enabled(false));
        assert!(!state.scan_enabled(false));
        assert!(!state.controls_enabled(true));
        state.snapshot.as_mut().unwrap().busy = Some("controller-a".into());
        assert!(!state.controls_enabled(false));
        state.snapshot.as_mut().unwrap().busy = None;
        state.snapshot.as_mut().unwrap().scanning = false;
        assert!(state.scan_enabled(false));
        state.snapshot.as_mut().unwrap().supported = false;
        assert!(!state.controls_enabled(false));
    }

    #[test]
    fn radio_must_be_known_on_for_mutations_but_scan_can_recheck() {
        let mut state = ViewState {
            snapshot: Some(Snapshot {
                supported: true,
                ..Snapshot::default()
            }),
            ..Default::default()
        };
        for adapter in [
            AdapterState::Checking,
            AdapterState::Off,
            AdapterState::Disabled,
            AdapterState::Unavailable,
            AdapterState::Unknown("Access denied".into()),
        ] {
            state.snapshot.as_mut().unwrap().adapter = adapter;
            assert!(!state.controls_enabled(false));
            assert!(state.scan_enabled(false));
            assert!(!state.scan_enabled(true));
        }
        state.snapshot.as_mut().unwrap().adapter = AdapterState::On;
        assert!(state.controls_enabled(false));
        state.snapshot.as_mut().unwrap().adapter = AdapterState::Off;
        assert!(!state.controls_enabled(false));
        assert!(state.scan_enabled(false));
        state.snapshot.as_mut().unwrap().scanning = true;
        assert!(!state.scan_enabled(false));
    }

    #[test]
    fn radio_labels_are_distinct_and_never_claim_ready() {
        assert_eq!(radio_heading(&AdapterState::On), "Bluetooth is on");
        assert_eq!(radio_heading(&AdapterState::Off), "Bluetooth is off");
        assert!(radio_guidance(&AdapterState::Off).contains("Turn on Bluetooth in"));
        assert!(radio_guidance(&AdapterState::Disabled).contains("airplane mode"));
        assert!(radio_guidance(&AdapterState::Unavailable).contains("doesn't prove"));
        for adapter in [
            AdapterState::Checking,
            AdapterState::Off,
            AdapterState::Disabled,
            AdapterState::Unavailable,
            AdapterState::Unknown("API detail".into()),
        ] {
            assert!(!radio_heading(&adapter).contains("Ready"));
            assert!(!radio_guidance(&adapter).contains("Ready"));
        }
        assert_eq!(
            radio_heading(&AdapterState::Unknown("Access denied by radio API".into())),
            "Bluetooth radio state unknown"
        );
    }

    #[test]
    fn preview_requires_explicit_debug_non_windows_opt_in() {
        assert!(!preview_enabled(None));
        assert!(!preview_enabled(Some("true")));
        assert_eq!(
            preview_enabled(Some("1")),
            cfg!(all(debug_assertions, not(windows)))
        );
    }

    #[test]
    fn startup_scan_can_be_disabled_without_disabling_default() {
        assert!(auto_scan_enabled(None));
        assert!(auto_scan_enabled(Some("true")));
        for value in ["0", "false", " OFF ", "no"] {
            assert!(!auto_scan_enabled(Some(value)));
        }
    }

    #[test]
    fn errors_persist_until_explicitly_dismissed_or_an_action_is_started() {
        let mut state = ViewState::default();
        state.apply(Event::Error("Turn on Bluetooth".into()));
        state.apply(Event::Notice("Scan complete".into()));
        assert_eq!(state.error.as_deref(), Some("Turn on Bluetooth"));
    }

    #[test]
    fn reconnect_text_does_not_promise_an_app_driven_link() {
        assert!(RECONNECT_HINT.contains("hasn't re-established"));
        assert!(!RECONNECT_HINT.contains("Press any button"));
        assert!(CONNECTION_REASON.contains("no supported call"));
        assert!(!CONNECTION_REASON.contains("Connect and disconnect are supported"));
    }

    #[test]
    fn device_summaries_do_not_claim_a_paired_controller_is_connected() {
        let mut paired = device("a");
        assert_eq!(device_summary(&paired), "Paired, not connected");
        paired.bluetooth_connected = Some(true);
        assert_eq!(device_summary(&paired), "Connected");
        let mut unpaired = device("b");
        unpaired.paired = false;
        unpaired.can_pair = true;
        assert_eq!(device_summary(&unpaired), "In pairing mode");
    }
}
