//! Consent and presentation for the two automatic pairing behaviors.

use crate::{
    bluetooth::{AutoRepairPhase, Device, Side, Snapshot},
    config::Config,
};

#[cfg(target_os = "linux")]
pub(super) const UNPAIR_DESCRIPTION: &str =
    "Removes the BlueZ pairing the moment a paired controller drops its link.";
#[cfg(not(target_os = "linux"))]
pub(super) const UNPAIR_DESCRIPTION: &str =
    "Removes the Windows pairing the moment a paired controller drops its link.";

#[cfg(target_os = "linux")]
pub(super) const UNPAIR_WARNING: &str = "With this on, a sleeping Joy-Con loses its BlueZ pairing immediately. Press SYNC and leave it in pairing mode to pair it again. If JoyPair isn't running when it disconnects, it stays unpaired until you pair it manually.";
#[cfg(not(target_os = "linux"))]
pub(super) const UNPAIR_WARNING: &str = "With this on, a sleeping Joy-Con loses its Windows pairing immediately. Press SYNC and leave it in pairing mode to pair it again. If JoyPair isn't running when it disconnects, it stays unpaired until you pair it manually.";

#[cfg(target_os = "linux")]
pub(super) const UNPAIR_STARTUP_WARNING: &str = "This also applies to controllers that are already sleeping. Disabling it stops future removals, but cannot cancel an operation BlueZ already started.";
#[cfg(not(target_os = "linux"))]
pub(super) const UNPAIR_STARTUP_WARNING: &str = "This also applies to controllers that are already sleeping. Disabling it stops future removals, but cannot cancel an operation Windows already started.";

pub(super) const AUTO_PAIR_DESCRIPTION: &str = "Pairs any unpaired Joy-Con that appears in SYNC mode, not only the controller whose pairing was removed.";

#[cfg(target_os = "linux")]
pub(super) const AUTO_PAIR_NOTE: &str = "Automatic pairing only acts on controllers BlueZ names Joy-Con (L) or Joy-Con (R). It never turns Bluetooth on.";
#[cfg(not(target_os = "linux"))]
pub(super) const AUTO_PAIR_NOTE: &str = "Automatic pairing only acts on controllers Windows names Joy-Con (L) or Joy-Con (R). It never turns Bluetooth on.";

#[cfg(target_os = "linux")]
pub(super) const SETTINGS_PATH: &str = "Saved in ~/.local/share/joypair/config.ini";
#[cfg(not(target_os = "linux"))]
pub(super) const SETTINGS_PATH: &str = "Saved in %LOCALAPPDATA%\\JoyPair\\config.ini";

pub(super) struct Settings {
    pub config: Config,
    pub await_unpair_confirmation: bool,
    pub initial_sent: bool,
}

impl Settings {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            await_unpair_confirmation: false,
            initial_sent: false,
        }
    }

    /// Enabling unpairing is only a request for consent. It must not change
    /// settings or send a backend command until the confirmation is accepted.
    pub fn request_unpair(&mut self, enabled: bool) -> Option<bool> {
        if enabled && !self.config.auto_repair {
            self.await_unpair_confirmation = true;
            None
        } else if !enabled {
            self.await_unpair_confirmation = false;
            Some(false)
        } else {
            None
        }
    }

    pub fn confirm_unpair(&mut self) -> Option<bool> {
        let pending = self.await_unpair_confirmation;
        self.await_unpair_confirmation = false;
        pending.then_some(true)
    }

    pub fn cancel(&mut self) {
        self.await_unpair_confirmation = false;
    }
}

pub(super) fn phase_title(phase: &AutoRepairPhase) -> &'static str {
    match phase {
        AutoRepairPhase::Off => "Off",
        AutoRepairPhase::Armed => "Watching",
        AutoRepairPhase::Unpairing { .. } => "Unpairing",
        AutoRepairPhase::WaitingForSync { .. } => "Waiting for SYNC",
        AutoRepairPhase::Pairing { .. } => "Pairing",
    }
}

pub(super) fn phase_detail(phase: &AutoRepairPhase, unpair: bool, auto_pair: bool) -> String {
    match phase {
        AutoRepairPhase::Off => "No automatic action is running.".into(),
        AutoRepairPhase::Armed => match (unpair, auto_pair) {
            (true, true) => {
                "Watching for a disconnection or for a controller in pairing mode.".into()
            }
            (true, false) => {
                "Watching for a paired Joy-Con to disconnect. After removal, press SYNC and pair it again.".into()
            }
            (false, true) => "Watching for an unpaired Joy-Con in pairing mode.".into(),
            (false, false) => "No automatic action is running.".into(),
        },
        AutoRepairPhase::Unpairing { name } => {
            if cfg!(target_os = "linux") {
                format!("Removing the BlueZ pairing for {name}.")
            } else {
                format!("Removing the Windows pairing for {name}.")
            }
        }
        AutoRepairPhase::WaitingForSync { side } => {
            let letter = match side {
                Side::Left => "L",
                Side::Right => "R",
            };
            if auto_pair {
                format!(
                    "Put Joy-Con {letter} in SYNC mode. Press and hold SYNC until the lights cycle, then JoyPair pairs it."
                )
            } else if cfg!(target_os = "linux") {
                format!(
                    "Click + Pair Joy-Con, then hold SYNC on Joy-Con {letter} until the lights cycle."
                )
            } else {
                format!(
                    "Put Joy-Con {letter} in SYNC mode. Press and hold SYNC until the lights cycle, then select Pair."
                )
            }
        }
        AutoRepairPhase::Pairing { name } => {
            if cfg!(target_os = "linux") {
                format!("Pairing {name} via BlueZ...")
            } else {
                format!("Pairing {name}. Follow any Windows consent prompt.")
            }
        }
    }
}

pub(super) fn phase_spinning(phase: &AutoRepairPhase) -> bool {
    matches!(
        phase,
        AutoRepairPhase::Unpairing { .. }
            | AutoRepairPhase::WaitingForSync { .. }
            | AutoRepairPhase::Pairing { .. }
    )
}

pub(super) fn waiting_for_side(snapshot: &Snapshot, side: Side) -> bool {
    snapshot.auto_repair
        && matches!(snapshot.auto_repair_phase, AutoRepairPhase::WaitingForSync { side: waiting } if waiting == side)
}

#[cfg(any(not(target_os = "linux"), test))]
pub(super) fn manual_pair_visible(snapshot: &Snapshot, device: &Device) -> bool {
    !waiting_for_side(snapshot, device.side)
}

pub(super) fn pairing_mode_label(snapshot: &Snapshot, device: &Device) -> Option<&'static str> {
    if device.paired || !device.can_pair {
        return None;
    }
    Some(
        if waiting_for_side(snapshot, device.side) || snapshot.auto_pair_any {
            "In pairing mode, pairing automatically"
        } else {
            "In pairing mode"
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bluetooth::HidStatus;

    #[test]
    fn concise_phase_titles_preserve_the_operation() {
        assert_eq!(phase_title(&AutoRepairPhase::Off), "Off");
        assert_eq!(phase_title(&AutoRepairPhase::Armed), "Watching");
        assert_eq!(
            phase_title(&AutoRepairPhase::Unpairing {
                name: "Left".into()
            }),
            "Unpairing"
        );
        assert_eq!(
            phase_title(&AutoRepairPhase::WaitingForSync { side: Side::Left }),
            "Waiting for SYNC"
        );
    }

    #[test]
    fn default_off_and_enable_requires_explicit_confirmation() {
        let mut settings = Settings::new(Config::default());
        assert!(!settings.config.auto_repair);
        assert_eq!(settings.confirm_unpair(), None);
        assert_eq!(settings.request_unpair(true), None);
        assert!(settings.await_unpair_confirmation);
        assert!(!settings.config.auto_repair);
        assert_eq!(settings.confirm_unpair(), Some(true));
        assert_eq!(settings.confirm_unpair(), None);
    }

    #[test]
    fn cancel_keeps_off_and_disabling_needs_no_confirmation() {
        let mut settings = Settings::new(Config::default());
        settings.request_unpair(true);
        settings.cancel();
        assert!(!settings.config.auto_repair);
        assert_eq!(settings.confirm_unpair(), None);
        settings.config.auto_repair = true;
        assert_eq!(settings.request_unpair(false), Some(false));
        assert!(!settings.await_unpair_confirmation);
    }

    #[test]
    fn warning_names_removal_sync_and_app_not_running_consequences() {
        assert!(UNPAIR_WARNING.contains("immediately"));
        assert!(UNPAIR_WARNING.contains("Press SYNC"));
        assert!(UNPAIR_WARNING.contains("stays unpaired"));
        assert!(UNPAIR_STARTUP_WARNING.contains("already sleeping"));
        assert!(AUTO_PAIR_NOTE.contains("never turns Bluetooth on"));
    }

    #[test]
    fn phase_details_describe_operations_not_a_verified_connection() {
        for phase in [
            AutoRepairPhase::Off,
            AutoRepairPhase::Armed,
            AutoRepairPhase::Unpairing {
                name: "Left".into(),
            },
            AutoRepairPhase::WaitingForSync { side: Side::Left },
            AutoRepairPhase::Pairing {
                name: "Left".into(),
            },
        ] {
            assert!(!phase_detail(&phase, true, true).contains(" connected"));
        }
        assert!(
            phase_detail(
                &AutoRepairPhase::WaitingForSync { side: Side::Right },
                true,
                true
            )
            .contains("SYNC")
        );
        assert!(
            phase_detail(
                &AutoRepairPhase::WaitingForSync { side: Side::Right },
                true,
                false
            )
            .contains(if cfg!(target_os = "linux") {
                "+ Pair Joy-Con"
            } else {
                "select Pair"
            })
        );
        assert!(phase_detail(&AutoRepairPhase::Armed, true, false).contains("disconnect"));
        assert!(phase_detail(&AutoRepairPhase::Armed, false, true).contains("pairing mode"));
    }

    #[test]
    fn waiting_suppresses_competing_pair_only_for_the_waiting_side() {
        let mut snapshot = Snapshot {
            auto_repair: true,
            auto_repair_phase: AutoRepairPhase::WaitingForSync { side: Side::Left },
            ..Snapshot::default()
        };
        let mut device = Device {
            id: "left".into(),
            name: "Joy-Con (L)".into(),
            side: Side::Left,
            paired: false,
            can_pair: true,
            bluetooth_connected: Some(false),
            hid_status: HidStatus::Unavailable,
        };
        assert!(!manual_pair_visible(&snapshot, &device));
        assert_eq!(
            pairing_mode_label(&snapshot, &device),
            Some("In pairing mode, pairing automatically")
        );
        device.side = Side::Right;
        assert!(manual_pair_visible(&snapshot, &device));
        snapshot.auto_repair = false;
        assert!(manual_pair_visible(&snapshot, &device));
        device.can_pair = false;
        assert_eq!(pairing_mode_label(&snapshot, &device), None);
    }

    #[test]
    fn auto_pair_any_marks_every_unpaired_controller_for_automatic_pairing() {
        let snapshot = Snapshot {
            auto_pair_any: true,
            ..Snapshot::default()
        };
        let device = Device {
            id: "right".into(),
            name: "Joy-Con (R)".into(),
            side: Side::Right,
            paired: false,
            can_pair: true,
            bluetooth_connected: Some(false),
            hid_status: HidStatus::Unavailable,
        };
        assert_eq!(
            pairing_mode_label(&snapshot, &device),
            Some("In pairing mode, pairing automatically")
        );
    }
}
