//! Small persisted settings file. This never stores pairing state or secrets.
use std::{
    fs,
    path::{Path, PathBuf},
};

/// High-level connection mode chosen by the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AppMode {
    /// Standard Windows Bluetooth stack (with optional immediate unpair + auto-pair on SYNC).
    #[default]
    WindowsBluetooth,
    /// Dedicated Direct HCI host over inbox WinUSB (Windows) or HCI_CHANNEL_USER (Linux)
    /// for ~270 ms normal-button wakes.
    DirectHci,
}

impl AppMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowsBluetooth => "windows",
            Self::DirectHci => "direct_hci",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "windows" | "standard" | "native" => Some(Self::WindowsBluetooth),
            "direct_hci" | "direct" | "instant" => Some(Self::DirectHci),
            _ => None,
        }
    }
}

/// UI color theme preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemePreference {
    /// Follow the operating system's light or dark appearance.
    #[default]
    System,
    /// Always use the light palette.
    Light,
    /// Always use the dark palette.
    Dark,
}

impl ThemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// Which virtual controller model to expose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtualGamepadKind {
    /// Standard Xbox 360 controller (ViGEmBus on Windows, `/dev/uinput` on Linux).
    Xbox360,
    /// Sony DualShock 4 with 6-axis gyro/accel (ViGEmBus on Windows, `/dev/uhid` on Linux).
    DualShock4,
    /// Authentic Nintendo Switch Joy-Con / Pro Controller HID passthrough via Linux
    /// `/dev/uhid` (real Steam/SDL Joy-Con detection, native gyro, and raw HD Rumble).
    SwitchNative,
}

// Default differs by platform (SwitchNative on Linux, Xbox360 on Windows).
#[allow(clippy::derivable_impls)]
impl Default for VirtualGamepadKind {
    fn default() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::SwitchNative
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Xbox360
        }
    }
}

impl VirtualGamepadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Xbox360 => "xbox360",
            Self::DualShock4 => "ds4",
            Self::SwitchNative => "switch_native",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "xbox360" | "xbox" | "x360" | "xinput" => Some(Self::Xbox360),
            "ds4" | "dualshock4" | "ps4" => Some(Self::DualShock4),
            "switch_native" | "switch" | "native" | "uhid" | "joycon" => Some(Self::SwitchNative),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Xbox360 => "Xbox 360",
            Self::DualShock4 => "DualShock 4 (Gyro)",
            Self::SwitchNative => "Native Joy-Con (UHID)",
        }
    }
}

/// Settings shared by the window and the Bluetooth worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Selected connection mode (`windows` or `direct_hci`).
    pub mode: AppMode,
    /// UI color theme (`system`, `light`, or `dark`).
    pub theme: ThemePreference,
    /// Opt-in: remove the Windows pairing as soon as a known Joy-Con loses its
    /// link, so the next SYNC-mode appearance can be paired again.
    pub auto_repair: bool,
    /// Opt-in: pair any unpaired Joy-Con that appears in pairing mode, not only
    /// the controller whose pairing was just removed.
    pub auto_pair_any: bool,
    /// Opt-in: read HID input reports from connected controllers.
    pub input_monitoring: bool,
    /// Opt-in: expose a virtual controller through ViGEmBus.
    pub virtual_gamepad: bool,
    /// Which virtual controller model to emulate (`xbox360` or `ds4`).
    pub virtual_gamepad_kind: VirtualGamepadKind,
    /// Opt-in: run a local Cemuhook DSU motion server on UDP 127.0.0.1:26760.
    pub dsu_server: bool,
    /// Present a left and right Joy-Con as one virtual gamepad.
    pub merge_joycons: bool,
    /// Swap the printed A/B and X/Y labels instead of preserving positions.
    pub swap_ab_xy: bool,
    /// Put connected Direct HCI controllers to sleep (`0x06 0x00`) when stopping Direct HCI.
    pub direct_hci_sleep_on_stop: bool,
    /// Remembered Direct HCI adapter identifier (`VID:PID` or adapter ID, e.g. `0B05:190E`)
    /// so Linux can reclaim the user's chosen dongle automatically across launches & reboots.
    pub direct_hci_adapter: Option<String>,
    /// Start JoyPair minimized in the tray at OS login.
    pub start_with_windows: bool,
    /// Hide to the system tray instead of quitting when closing the window in Direct HCI mode.
    pub minimize_to_tray: bool,
    /// Check for Windows releases at startup and periodically while running.
    pub automatic_update_checks: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: AppMode::WindowsBluetooth,
            theme: ThemePreference::System,
            auto_repair: false,
            auto_pair_any: false,
            input_monitoring: false,
            virtual_gamepad: false,
            virtual_gamepad_kind: VirtualGamepadKind::default(),
            dsu_server: false,
            merge_joycons: true,
            swap_ab_xy: false,
            direct_hci_sleep_on_stop: true,
            direct_hci_adapter: None,
            start_with_windows: false,
            minimize_to_tray: true,
            automatic_update_checks: true,
        }
    }
}

/// Directory used for logs, settings, and Direct HCI link keys.
///
/// - Windows: `%LOCALAPPDATA%\JoyPair`
/// - Linux/Unix: `$XDG_DATA_HOME/joypair` or `$HOME/.local/share/joypair`
///   (honors `LOCALAPPDATA` first if explicitly set, e.g. in test sandboxes).
pub fn data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("JoyPair");
    }
    #[cfg(unix)]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("joypair");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("joypair");
        }
    }
    std::env::current_dir().unwrap_or_default().join("JoyPair")
}

fn config_path() -> PathBuf {
    data_dir().join("config.ini")
}

impl Config {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("Couldn't create settings folder: {error}"))?;
        }
        let text = format!(
            "mode={}\ntheme={}\nauto_repair={}\nauto_pair_any={}\ninput_monitoring={}\nvirtual_gamepad={}\nvirtual_gamepad_kind={}\ndsu_server={}\nmerge_joycons={}\nswap_ab_xy={}\ndirect_hci_sleep_on_stop={}\ndirect_hci_adapter={}\nstart_with_windows={}\nminimize_to_tray={}\nautomatic_update_checks={}\n",
            self.mode.as_str(),
            self.theme.as_str(),
            self.auto_repair,
            self.auto_pair_any,
            self.input_monitoring,
            self.virtual_gamepad,
            self.virtual_gamepad_kind.as_str(),
            self.dsu_server,
            self.merge_joycons,
            self.swap_ab_xy,
            self.direct_hci_sleep_on_stop,
            self.direct_hci_adapter.as_deref().unwrap_or(""),
            self.start_with_windows,
            self.minimize_to_tray,
            self.automatic_update_checks
        );
        fs::write(path, text).map_err(|error| format!("Couldn't save settings: {error}"))
    }

    /// Tolerant key=value parser. Unknown keys and malformed values keep defaults.
    pub fn parse(text: &str) -> Self {
        let mut config = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"');
            match key.as_str() {
                "mode" => {
                    if let Some(parsed) = AppMode::parse(value) {
                        config.mode = parsed;
                    }
                }
                "theme" => {
                    if let Some(parsed) = ThemePreference::parse(value) {
                        config.theme = parsed;
                    }
                }
                "auto_repair" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.auto_repair = parsed;
                    }
                }
                "auto_pair_any" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.auto_pair_any = parsed;
                    }
                }
                "input_monitoring" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.input_monitoring = parsed;
                    }
                }
                "virtual_gamepad" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.virtual_gamepad = parsed;
                    }
                }
                "virtual_gamepad_kind" => {
                    if let Some(parsed) = VirtualGamepadKind::parse(value) {
                        config.virtual_gamepad_kind = parsed;
                    }
                }
                "dsu_server" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.dsu_server = parsed;
                    }
                }
                "merge_joycons" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.merge_joycons = parsed;
                    }
                }
                "swap_ab_xy" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.swap_ab_xy = parsed;
                    }
                }
                "direct_hci_sleep_on_stop" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.direct_hci_sleep_on_stop = parsed;
                    }
                }
                "direct_hci_adapter" => {
                    config.direct_hci_adapter = if value.is_empty() {
                        None
                    } else {
                        Some(value.to_string())
                    };
                }
                "start_with_windows" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.start_with_windows = parsed;
                    }
                }
                "minimize_to_tray" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.minimize_to_tray = parsed;
                    }
                }
                "automatic_update_checks" => {
                    if let Some(parsed) = parse_bool(value) {
                        config.automatic_update_checks = parsed;
                    }
                }
                // Older builds stored a grace period. Unpairing is immediate
                // now, so the key is accepted and ignored.
                "grace_seconds" => {}
                _ => {}
            }
        }
        config
    }
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe_and_reversible() {
        let config = Config::default();
        assert_eq!(config.theme, ThemePreference::System);
        assert!(!config.auto_repair);
        assert!(!config.auto_pair_any);
        assert!(!config.input_monitoring);
        assert!(!config.virtual_gamepad);
        assert_eq!(config.virtual_gamepad_kind, VirtualGamepadKind::default());
        assert_eq!(
            VirtualGamepadKind::parse("switch_native"),
            Some(VirtualGamepadKind::SwitchNative)
        );
        assert!(!config.dsu_server);
        assert!(config.merge_joycons);
        assert!(!config.swap_ab_xy);
    }

    #[test]
    fn parses_settings_and_ignores_noise() {
        let config = Config::parse(
            "# comment\nauto_repair=YES\nauto_pair_any=on\ninput_monitoring=yes\nvirtual_gamepad=1\nmerge_joycons=off\nswap_ab_xy=true\nunknown=1\nmalformed line\n",
        );
        assert!(config.auto_repair);
        assert!(config.auto_pair_any);
        assert!(config.input_monitoring);
        assert!(config.virtual_gamepad);
        assert!(!config.merge_joycons);
        assert!(config.swap_ab_xy);
        assert!(config.automatic_update_checks);

        let config = Config::parse("auto_repair=0\nauto_pair_any=not-a-bool\n");
        assert!(!config.auto_repair);
        assert!(!config.auto_pair_any);
    }

    #[test]
    fn legacy_grace_period_is_ignored() {
        let config = Config::parse("auto_repair=true\ngrace_seconds=10\n");
        assert!(config.auto_repair);
        assert!(!config.auto_pair_any);
    }

    #[test]
    fn round_trip_preserves_values() {
        let path = std::env::temp_dir().join(format!(
            "joypair-config-{}-{}.ini",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = Config {
            mode: AppMode::DirectHci,
            theme: ThemePreference::Light,
            auto_repair: true,
            auto_pair_any: true,
            input_monitoring: true,
            virtual_gamepad: true,
            virtual_gamepad_kind: VirtualGamepadKind::DualShock4,
            dsu_server: true,
            merge_joycons: false,
            swap_ab_xy: true,
            direct_hci_sleep_on_stop: false,
            direct_hci_adapter: Some("0B05:190E".into()),
            start_with_windows: true,
            minimize_to_tray: false,
            automatic_update_checks: false,
        };
        config.save_to(&path).unwrap();
        assert_eq!(Config::load_from(&path), config);
        let _ = fs::remove_file(&path);
    }
}
