//! Unified Instant Wake (Direct HCI) Controllers view and Settings view for GPUI.

use gpui::{AnyElement, Context, Div, FontWeight, IntoElement, div, prelude::*, px, rgb, rgba};

use crate::config::{AppMode, ThemePreference, VirtualGamepadKind};
use crate::direct_hci::{AdapterInfo, service::DirectHciSnapshot};
use crate::input::ControllerKind;

use super::{PairingApp, View, controller_glyph, theme};

impl PairingApp {
    // -------------------------------------------------------------------------
    // Unified Home Screen in Instant Wake Mode (AppMode::DirectHci)
    // -------------------------------------------------------------------------

    pub(super) fn direct_controllers_header(&self, cx: &mut Context<Self>) -> Div {
        let snap = &self.direct_hci_snapshot;
        let (heading, color) = direct_hci_heading(snap);
        let busy = snap.driver_busy;
        #[cfg(target_os = "linux")]
        let busy = busy || self.direct_handoff.is_some();

        let action_button = if snap.running && snap.ready {
            if snap.pairing_mode {
                let label = match snap.pairing_seconds_left {
                    Some(secs) => format!("Done pairing ({secs}s)"),
                    None => "Done pairing".into(),
                };
                theme::button(
                    "direct-cancel-pair",
                    label,
                    !busy,
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.direct_hci.cancel_pairing_window();
                        cx.notify();
                    }),
                )
            } else {
                theme::button(
                    "direct-pair-new",
                    "+ Pair Joy-Con",
                    !busy,
                    theme::Tone::Primary,
                    cx.listener(|this, _, _, cx| {
                        this.direct_hci.begin_pairing_window(60);
                        cx.notify();
                    }),
                )
            }
        } else {
            theme::button(
                "direct-refresh",
                "Refresh",
                snap.supported && !busy,
                theme::Tone::Secondary,
                cx.listener(|this, _, _, cx| {
                    if !this.preview_mode {
                        this.direct_hci.refresh_adapters();
                    }
                    cx.notify();
                }),
            )
        };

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
                    .flex_1()
                    .min_w(px(0.0))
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
                            .min_w(px(0.0))
                            .child(theme::dot(color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_sm()
                                    .text_color(rgb(theme::palette().muted))
                                    .child(heading),
                            ),
                    ),
            )
            .child(action_button)
    }

    pub(super) fn direct_controllers_main(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .child(self.direct_controllers_header(cx))
            .child(
                div()
                    .id("joypair-direct-controllers-content")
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
                            .children(self.direct_controllers_body(cx)),
                    ),
            )
    }

    fn direct_controllers_body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut body: Vec<AnyElement> = Vec::new();
        let snap = &self.direct_hci_snapshot;

        if !snap.supported {
            body.push(
                theme::card()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Instant Wake Mode requires Windows or Linux"),
                    )
                    .child(theme::muted(
                        "Direct HCI talks to a Bluetooth adapter over inbox Windows WinUSB or Linux HCI_CHANNEL_USER.",
                    ))
                    .into_any_element(),
            );
            return body;
        }

        if let Some(error) = &snap.error
            && !error.starts_with("ViGEmBus isn't available")
            && !error.starts_with("/dev/uhid isn't accessible")
            && !error.starts_with("/dev/uinput isn't accessible")
        {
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
                                    .child("Instant Wake needs attention"),
                            )
                            .child(theme::button(
                                "direct-dismiss-error",
                                "Dismiss",
                                true,
                                theme::Tone::Secondary,
                                cx.listener(|this, _, _, cx| {
                                    this.direct_hci.dismiss_error();
                                    cx.notify();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme::palette().text))
                            .child(error.clone()),
                    )
                    .into_any_element(),
            );
        }

        if snap.pairing_mode {
            let countdown = snap
                .pairing_seconds_left
                .map(|s| format!("{s}s left"))
                .unwrap_or_else(|| "Active".into());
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
                            .child(theme::badge(countdown, theme::palette().accent)),
                    )
                    .child(theme::muted(
                        "Hold the small SYNC button on the Joy-Con's rail until its lights cycle. Pairing stops automatically once you're done so normal-button wakes stay fast.",
                    ))
                    .into_any_element(),
            );
        } else if let Some(notice) = &snap.notice {
            body.push(
                div()
                    .text_sm()
                    .text_color(rgb(theme::palette().muted))
                    .child(notice.clone())
                    .into_any_element(),
            );
        }

        #[cfg(target_os = "linux")]
        if self.direct_handoff.is_some() {
            body.push(theme::muted("Disconnecting Joy-Cons from BlueZ…").into_any_element());
        }
        #[cfg(target_os = "linux")]
        if let Some(error) = &self.direct_handoff_error {
            body.push(
                theme::card()
                    .border_color(rgb(theme::palette().red))
                    .child(theme::muted(error.clone()))
                    .child(theme::button(
                        "dismiss-direct-handoff-error",
                        "Dismiss",
                        true,
                        theme::Tone::Secondary,
                        cx.listener(|this, _, _, cx| {
                            this.direct_handoff_error = None;
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }

        #[cfg(target_os = "linux")]
        if snap.bonds_to_repair > 0 {
            let message = if snap.bonds_to_repair == 1 {
                "A Joy-Con was paired with BlueZ and its old Instant Wake pairing was removed."
            } else {
                "Joy-Cons were paired with BlueZ and their old Instant Wake pairings were removed."
            };
            body.push(
                theme::card()
                    .child(theme::muted(message))
                    .child(theme::muted("Click + Pair Joy-Con and hold SYNC on each Joy-Con you want to use with Instant Wake."))
                    .into_any_element(),
            );
        }

        let os_bt_connected: Vec<(String, String)> = self
            .state
            .snapshot
            .as_ref()
            .map(|bt| {
                bt.devices
                    .iter()
                    .filter(|d| d.bluetooth_connected == Some(true))
                    .map(|d| (d.id.clone(), d.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if !os_bt_connected.is_empty() {
            let os_stack = if cfg!(target_os = "linux") {
                "Standard Bluetooth (BlueZ)"
            } else {
                "Windows Bluetooth"
            };
            let names = os_bt_connected
                .iter()
                .map(|(_, name)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            #[cfg(target_os = "linux")]
            let os_bt_ids: Vec<String> = os_bt_connected.iter().map(|(id, _)| id.clone()).collect();
            let can_pair_direct =
                snap.running && snap.ready && snap.pairing_seconds_left.is_none();
            #[cfg(target_os = "linux")]
            let can_pair_direct = can_pair_direct && self.direct_handoff.is_none();
            let mut card_actions = div().flex().items_center().flex_wrap().gap_2();
            if can_pair_direct {
                card_actions = card_actions.child(theme::button(
                    "direct-move-from-os-bt",
                    "+ Pair to Instant Wake",
                    true,
                    theme::Tone::Primary,
                    cx.listener(move |this, _, _, cx| {
                        #[cfg(target_os = "linux")]
                        {
                            let (send, receive) = std::sync::mpsc::channel();
                            this.direct_handoff_error = None;
                            let command = crate::bluetooth::Command::DisconnectForDirectHci(
                                os_bt_ids.clone(),
                                send,
                            );
                            match this.backend.send(command) {
                                Ok(()) => this.direct_handoff = Some(receive),
                                Err(error) => this.direct_handoff_error = Some(error),
                            }
                        }
                        #[cfg(not(target_os = "linux"))]
                        this.direct_hci.begin_pairing_window(60);
                        cx.notify();
                    }),
                ));
            }
            card_actions = card_actions.child(theme::button(
                "direct-switch-to-os-bt",
                if cfg!(target_os = "linux") {
                    "Switch to BlueZ"
                } else {
                    "Switch to Windows BT"
                },
                true,
                theme::Tone::Secondary,
                cx.listener(|this, _, _, cx| {
                    this.set_app_mode(AppMode::WindowsBluetooth, cx);
                }),
            ));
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
                                    .child(format!("Connected to {os_stack} instead")),
                            ),
                    )
                    .child(theme::muted(format!(
                        "{names} connected to {os_stack} instead of Instant Wake (each Joy-Con wakes the last Bluetooth adapter it was paired with). Click + Pair to Instant Wake and hold SYNC on each rail to move them here, or switch back to {os_stack}."
                    )))
                    .child(card_actions)
                    .into_any_element(),
            );
        }

        let any_ready = snap.adapters.iter().any(|a| a.direct_ready);
        if !snap.probed && !snap.running {
            body.push(
                theme::card()
                    .items_center()
                    .py_8()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .child("Starting Bluetooth adapter..."),
                    )
                    .child(theme::muted(
                        "Preparing your Bluetooth adapter for instant Joy-Con wakes...",
                    ))
                    .into_any_element(),
            );
            return body;
        }
        if !any_ready && !snap.running {
            // One-time setup card directly on the home screen.
            body.push(self.direct_setup_card(cx).into_any_element());
            return body;
        }

        // Connected Joy-Cons (live sticks, buttons, battery, wake time)
        if !snap.controllers.is_empty() {
            body.push(
                div()
                    .pt_1()
                    .child(theme::section_label("CONNECTED"))
                    .into_any_element(),
            );
            for controller in &snap.controllers {
                let wake_ms = snap.reconnect_ms_by_key.get(&controller.key).copied();
                let card = self.input_controller_card(controller, wake_ms, cx);
                body.push(card.into_any_element());
            }
        }

        // Sleeping / paired controllers
        let sleeping: Vec<_> = snap
            .paired_controllers
            .iter()
            .filter(|c| !c.connected)
            .collect();
        if !sleeping.is_empty() {
            body.push(
                div()
                    .pt_1()
                    .flex()
                    .flex_col()
                    .gap_0()
                    .child(theme::section_label("PAIRED TO THIS ADAPTER (SLEEPING)"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::palette().subtle))
                            .child("Pairings are stored per Bluetooth adapter. If you paired a controller to another adapter or console, use + Pair Joy-Con and hold SYNC."),
                    )
                    .into_any_element(),
            );
            for entry in sleeping {
                let label = entry
                    .kind
                    .map_or("Joy-Con / Switch controller", ControllerKind::label);
                let mut row = theme::card().child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(controller_glyph(
                                    entry.kind.unwrap_or(ControllerKind::JoyConLeft),
                                ))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_0()
                                        .child(
                                            div()
                                                .text_base()
                                                .font_weight(FontWeight::BOLD)
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(rgb(theme::palette().subtle))
                                                .child("Press any button to wake"),
                                        ),
                                ),
                        )
                        .child(theme::badge("Sleeping", theme::palette().subtle)),
                );
                if let Some(ms) = entry.last_reconnect_ms {
                    row = row.child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::palette().subtle))
                            .child(format!("Last wake: {ms} ms")),
                    );
                }
                body.push(row.into_any_element());
            }
        }

        // Friendly empty state when ready and no controllers are paired yet
        if snap.controllers.is_empty() && snap.paired_controllers.is_empty() {
            body.push(
                theme::card()
                    .items_center()
                    .py_8()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .child(if snap.ready {
                                "Pair your Joy-Cons once"
                            } else {
                                "Starting Bluetooth adapter..."
                            }),
                    )
                    .child(theme::muted(if snap.ready {
                        "Click + Pair Joy-Con above, then hold SYNC on each rail until the lights cycle. After pairing once, pressing any normal button wakes them automatically."
                    } else {
                        "Preparing your Bluetooth adapter for instant Joy-Con wakes..."
                    }))
                    .into_any_element(),
            );
        }

        // Compact Virtual Xbox 360 gamepad status strip on home screen
        body.push(self.direct_gamepad_strip(cx).into_any_element());
        body
    }

    fn direct_setup_card(&self, cx: &mut Context<Self>) -> Div {
        let snap = &self.direct_hci_snapshot;
        let single_adapter = snap.adapters.len() == 1;
        let busy = snap.driver_busy;

        let mut card = theme::card()
            .border_color(rgb(theme::palette().accent))
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .child("One-time setup for Instant Wake"),
            )
            .child(theme::muted(
                "Instant Wake lets your Joy-Cons reconnect on any normal button press (~270 ms) without SYNC, and starts automatically in the background.",
            ));

        if snap.adapters.is_empty() {
            card = card.child(theme::muted(
                "No USB Bluetooth adapter was detected yet. Plug in a dedicated USB Bluetooth dongle and click Refresh.",
            ));
        } else if cfg!(target_os = "linux") {
            let cap_ok = {
                #[cfg(target_os = "linux")]
                {
                    crate::direct_hci::transport_linux::has_cap_net_admin()
                }
                #[cfg(not(target_os = "linux"))]
                {
                    false
                }
            };
            if single_adapter {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_3()
                        .rounded_md()
                        .bg(rgba((theme::palette().yellow << 8) | 0x18))
                        .border_1()
                        .border_color(rgba((theme::palette().yellow << 8) | 0x66))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::palette().yellow))
                                .child("Note: Only one Bluetooth adapter found"),
                        )
                        .child(theme::muted(
                            "Direct HCI takes exclusive ownership of one Bluetooth radio, which pauses BlueZ for headphones, mice, and keyboards until you restore it. If you don't use Bluetooth for other devices on this PC, using your only adapter works fine; otherwise, stick with Standard Bluetooth (BlueZ) or add a second USB dongle.",
                        )),
                );
            }
            card = card.child(theme::muted(if cap_ok {
                "Choose a spare Bluetooth adapter below to switch from BlueZ to Direct HCI. You can restore BlueZ anytime in one click."
            } else {
                "Click Set up below and approve one Polkit password prompt. JoyPair will power off the selected adapter, grant itself CAP_NET_ADMIN, enable /dev/uhid & /dev/uinput, and restart automatically."
            }));
            for (idx, adapter) in snap.adapters.iter().enumerate() {
                if let Some(hci_name) = adapter.instance_id.clone() {
                    let is_down = adapter.driver_hint.contains("powered off");
                    let adapter_for_modal = adapter.clone();
                    let mut btns = div().flex().items_center().gap_2();
                    if is_down {
                        btns = btns.child(theme::button(
                            format!("setup-restore-{idx}"),
                            "Restore BlueZ",
                            !busy,
                            theme::Tone::Secondary,
                            cx.listener(move |this, _, _, cx| {
                                this.restore_direct_adapter(hci_name.clone(), cx);
                            }),
                        ));
                    }
                    if !adapter.direct_ready {
                        let is_builtin = adapter.is_external == Some(false);
                        btns = btns.child(theme::button(
                            format!("setup-bind-{idx}"),
                            "Set up for Direct HCI...",
                            !busy,
                            if single_adapter || is_builtin {
                                theme::Tone::Danger
                            } else {
                                theme::Tone::Primary
                            },
                            cx.listener(move |this, _, _, cx| {
                                this.pending_direct_bind = Some(adapter_for_modal.clone());
                                cx.notify();
                            }),
                        ));
                    }
                    let mut title_row = div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!(
                                    "{} ({:04X}:{:04X})",
                                    adapter.label, adapter.vid, adapter.pid
                                )),
                        );
                    if adapter.is_external == Some(true) {
                        if single_adapter {
                            title_row = title_row.child(theme::badge(
                                "External dongle (only adapter)",
                                theme::palette().yellow,
                            ));
                        } else {
                            title_row = title_row.child(theme::badge(
                                "Dedicated spare (Recommended)",
                                theme::palette().accent,
                            ));
                        }
                    } else if adapter.is_external == Some(false) {
                        title_row = title_row.child(theme::badge(
                            if single_adapter {
                                "Built-in (only adapter)"
                            } else {
                                "Built-in"
                            },
                            theme::palette().subtle,
                        ));
                    }
                    card = card.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .p_3()
                            .rounded_md()
                            .bg(rgb(theme::palette().elevated))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0()
                                    .flex_auto()
                                    .min_w(px(120.0))
                                    .child(title_row)
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::palette().subtle))
                                            .child(adapter.driver_hint.clone()),
                                    ),
                            )
                            .child(btns),
                    );
                }
            }
        } else if !single_adapter {
            card = card.child(theme::muted(
                "Choose a dedicated Bluetooth dongle below to bind to Microsoft's inbox WinUSB driver. Your other Bluetooth adapter stays untouched for headphones, mice, and keyboards.",
            ));
            for (idx, adapter) in snap.adapters.iter().enumerate() {
                if let Some(instance_id) = adapter.instance_id.clone() {
                    let adapter_for_modal = adapter.clone();
                    let is_winusb = adapter.driver_hint.starts_with("WinUSB");
                    card = card.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .p_3()
                            .rounded_md()
                            .bg(rgb(theme::palette().elevated))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_0()
                                    .flex_auto()
                                    .min_w(px(120.0))
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(format!(
                                                "{} ({:04X}:{:04X})",
                                                adapter.label, adapter.vid, adapter.pid
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(rgb(theme::palette().subtle))
                                            .child(adapter.driver_hint.clone()),
                                    ),
                            )
                            .child(if is_winusb {
                                theme::button(
                                    format!("setup-restore-{idx}"),
                                    "Restore Windows BT",
                                    !busy,
                                    theme::Tone::Secondary,
                                    cx.listener(move |this, _, _, cx| {
                                        this.restore_direct_adapter(instance_id.clone(), cx);
                                    }),
                                )
                            } else {
                                theme::button(
                                    format!("setup-bind-{idx}"),
                                    "Set up this dongle...",
                                    !busy,
                                    theme::Tone::Primary,
                                    cx.listener(move |this, _, _, cx| {
                                        this.pending_direct_bind = Some(adapter_for_modal.clone());
                                        cx.notify();
                                    }),
                                )
                            }),
                    );
                }
            }
        } else if let Some(only) = snap.adapters.first() {
            let is_winusb = only.driver_hint.starts_with("WinUSB");
            if is_winusb {
                card = card.child(theme::muted(format!(
                    "{} is bound to WinUSB, but Windows hasn't finished activating it yet ({}). If Windows requested a reboot after binding, restart once — or restore Windows Bluetooth below.",
                    only.label, only.driver_hint
                )));
                if let Some(instance_id) = only.instance_id.clone() {
                    card = card.child(
                        div().flex().items_center().gap_2().child(theme::button(
                            "setup-restore-single",
                            "Restore Windows BT",
                            !busy,
                            theme::Tone::Secondary,
                            cx.listener(move |this, _, _, cx| {
                                this.restore_direct_adapter(instance_id.clone(), cx);
                            }),
                        )),
                    );
                }
            } else {
                card = card
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .p_3()
                            .rounded_md()
                            .bg(rgba((theme::palette().yellow << 8) | 0x18))
                            .border_1()
                            .border_color(rgba((theme::palette().yellow << 8) | 0x66))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(theme::palette().yellow))
                                    .child("Recommended: plug in a dedicated USB Bluetooth dongle"),
                            )
                            .child(theme::muted(
                                "Only one Bluetooth adapter was found on this PC. Plugging in an inexpensive secondary USB Bluetooth dongle lets JoyPair own that dongle permanently while your built-in Bluetooth keeps working for headphones, mice, and keyboards.",
                            )),
                    )
                    .child(
                        div()
                            .id("setup-advanced-toggle")
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::palette().accent))
                            .child(if self.direct_advanced_open {
                                "Hide advanced built-in adapter option"
                            } else {
                                "Advanced: use my built-in adapter instead"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.direct_advanced_open = !this.direct_advanced_open;
                                cx.notify();
                            })),
                    );
                if self.direct_advanced_open {
                    let only_clone = only.clone();
                    card = card
                        .child(theme::muted(
                            "Warning: Binding your only Bluetooth adapter pauses Windows Bluetooth (headphones, mice, keyboards) until you click Restore Windows BT in Settings. Your OEM driver stays untouched in Windows DriverStore.",
                        ))
                        .child(
                            div().flex().items_center().gap_2().child(theme::button(
                                "setup-bind-single",
                                "Bind built-in adapter to WinUSB...",
                                !busy && only.instance_id.is_some(),
                                theme::Tone::Danger,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_direct_bind = Some(only_clone.clone());
                                    cx.notify();
                                }),
                            )),
                        );
                }
            }
        }

        card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .pt_2()
                .border_t_1()
                .border_color(rgb(theme::palette().border))
                .child(
                    theme::muted(if cfg!(target_os = "linux") {
                        "Prefer leaving BlueZ untouched? Standard Linux Bluetooth mode stays available anytime."
                    } else {
                        "Prefer no driver changes? Standard Windows Bluetooth mode stays available anytime."
                    })
                    .flex_1()
                    .min_w(px(0.0)),
                )
                .child(theme::button(
                    "setup-use-windows-bt",
                    if cfg!(target_os = "linux") {
                        "Use Standard BlueZ"
                    } else {
                        "Use Windows Bluetooth"
                    },
                    !busy,
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.set_app_mode(AppMode::WindowsBluetooth, cx);
                    }),
                )),
        )
    }

    fn direct_gamepad_strip(&self, cx: &mut Context<Self>) -> Div {
        let snap = &self.direct_hci_snapshot;
        let vpad_on = self.settings.config.virtual_gamepad;
        let kind_label = self.settings.config.virtual_gamepad_kind.label();
        let dsu_on = self.settings.config.dsu_server;
        let dsu_suffix = if dsu_on {
            match &snap.dsu_status {
                Some(status) => format!(" · DSU {status}"),
                None => " · DSU UDP 26760".to_string(),
            }
        } else {
            String::new()
        };
        let (dot_color, summary) = if !vpad_on && !dsu_on {
            (
                theme::palette().subtle,
                "Virtual controller & DSU motion are off — enable in Settings for Steam, PC games, or emulators.".to_string(),
            )
        } else if !vpad_on && dsu_on {
            (
                theme::palette().green,
                format!(
                    "DSU motion server active{}",
                    snap.dsu_status
                        .as_deref()
                        .map(|s| format!(": {s}"))
                        .unwrap_or_else(|| " on 127.0.0.1:26760".into())
                ),
            )
        } else if !snap.driver_available {
            let missing_msg = if cfg!(target_os = "linux") {
                if let Some(err) = &snap.error
                    && (err.starts_with("/dev/uhid") || err.starts_with("/dev/uinput"))
                {
                    format!("{err}{dsu_suffix}")
                } else {
                    let dev = match self.settings.config.virtual_gamepad_kind {
                        VirtualGamepadKind::Xbox360 => "/dev/uinput",
                        VirtualGamepadKind::SwitchNative | VirtualGamepadKind::DualShock4 => {
                            "/dev/uhid"
                        }
                    };
                    format!(
                        "{dev} not accessible. Enable access in Settings for {kind_label} output.{dsu_suffix}"
                    )
                }
            } else {
                format!(
                    "ViGEmBus driver not detected — install ViGEmBus for virtual {kind_label} output.{dsu_suffix}"
                )
            };
            (theme::palette().yellow, missing_msg)
        } else if snap.outputs.iter().any(|o| o.plugged) {
            let names: Vec<_> = snap
                .outputs
                .iter()
                .filter(|o| o.plugged)
                .map(|o| o.label.as_str())
                .collect();
            (
                theme::palette().green,
                format!("{kind_label} active: {}{dsu_suffix}", names.join(", ")),
            )
        } else {
            let ready_msg = if cfg!(target_os = "linux") {
                format!("{kind_label} ready. Attaches automatically when a Joy-Con wakes.{dsu_suffix}")
            } else {
                format!(
                    "{kind_label} ready (ViGEmBus detected) — plugs in when a Joy-Con wakes.{dsu_suffix}"
                )
            };
            (theme::palette().green, ready_msg)
        };

        theme::card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .flex_auto()
                        .min_w(px(0.0))
                        .child(theme::dot(dot_color))
                        .child(
                            div()
                                .flex_auto()
                                .min_w(px(0.0))
                                .text_sm()
                                .text_color(rgb(theme::palette().muted))
                                .child(summary),
                        ),
                )
                .child(theme::button(
                    "home-open-settings",
                    "Settings",
                    true,
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.view = View::Settings;
                        cx.notify();
                    }),
                )),
        )
    }

    // -------------------------------------------------------------------------
    // Unified Settings View (View::Settings)
    // -------------------------------------------------------------------------

    pub(super) fn settings_main(&self, cx: &mut Context<Self>) -> Div {
        let mode_label = match self.settings.config.mode {
            AppMode::DirectHci => "Instant Wake Mode (Direct HCI)",
            AppMode::WindowsBluetooth if cfg!(target_os = "linux") => "Standard Bluetooth Mode (BlueZ)",
            AppMode::WindowsBluetooth => "Standard Windows Bluetooth Mode",
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .child(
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
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(theme::palette().muted))
                                    .child(mode_label),
                            ),
                    ),
            )
            .child(
                div()
                    .id("joypair-settings-content")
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
                            .children(self.settings_body(cx)),
                    ),
            )
    }

    fn settings_body(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut body: Vec<AnyElement> = Vec::new();
        let mode = self.settings.config.mode;

        #[cfg(windows)]
        if let Some(updates) = &self.updates {
            body.push(self.updates_card(updates, cx).into_any_element());
        }
        body.push(self.mode_selector_card(cx).into_any_element());
        body.push(self.appearance_card(cx).into_any_element());
        body.push(self.background_startup_card(cx).into_any_element());
        body.push(self.gamepad_settings_card(cx).into_any_element());

        match mode {
            AppMode::DirectHci => {
                body.push(self.direct_hci_adapters_card(cx).into_any_element());
                body.push(self.direct_hci_advanced_drawer(cx).into_any_element());
            }
            AppMode::WindowsBluetooth => {
                body.push(self.settings_card(cx).into_any_element());
                body.push(self.details(cx).into_any_element());
            }
        }
        body
    }

    fn mode_selector_card(&self, cx: &mut Context<Self>) -> Div {
        let current = self.settings.config.mode;
        let busy = self.direct_hci_snapshot.driver_busy;

        let option = |id: &'static str,
                      title: &'static str,
                      desc: &'static str,
                      badge: &'static str,
                      selected: bool,
                      target: AppMode,
                      cx: &mut Context<Self>| {
            let mut row = div()
                .id(id)
                .flex()
                .items_start()
                .justify_between()
                .gap_3()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(if selected {
                    theme::palette().accent
                } else {
                    theme::palette().border
                }))
                .bg(if selected {
                    rgba((theme::palette().accent << 8) | 0x1a)
                } else {
                    rgb(theme::palette().elevated)
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .flex_auto()
                        .min_w(px(0.0))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(theme::palette().text))
                                .child(title),
                        )
                        .child(div().text_xs().text_color(rgb(theme::palette().muted)).child(desc)),
                )
                .child(theme::badge(
                    if selected { "Active" } else { badge },
                    if selected {
                        theme::palette().green
                    } else {
                        theme::palette().subtle
                    },
                ));
            if !busy {
                row = row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                    this.set_app_mode(target, cx);
                }));
            }
            row
        };

        let has_spare_adapter = self.direct_hci_snapshot.adapters.len() >= 2;
        if cfg!(target_os = "linux") {
            let bluez_option = option(
                "mode-windows-bt",
                if has_spare_adapter {
                    "Standard Bluetooth (BlueZ)"
                } else {
                    "Standard Bluetooth (BlueZ · Recommended)"
                },
                "Uses Linux BlueZ and kernel hid-nintendo with zero adapter disruption so headphones, mice, and keyboards keep working. Supports + Pair Joy-Con, normal-button wakes (with Fast Page Scan), native Steam Joy-Cons, and live input preview.",
                "Select",
                current == AppMode::WindowsBluetooth,
                AppMode::WindowsBluetooth,
                cx,
            );
            let direct_option = option(
                "mode-direct-hci",
                if has_spare_adapter {
                    "Instant Wake (Direct HCI · Recommended)"
                } else {
                    "Instant Wake (Direct HCI)"
                },
                if has_spare_adapter {
                    "2+ Bluetooth adapters detected. Dedicate a spare adapter over Linux HCI_CHANNEL_USER for ~270 ms wakes, Sleep-on-Quit, and /dev/uhid Native Joy-Con passthrough while your main BlueZ adapter stays untouched."
                } else {
                    "Takes exclusive ownership of one Bluetooth adapter over Linux HCI_CHANNEL_USER for ~270 ms wakes, Sleep-on-Quit, and /dev/uhid Native Joy-Con passthrough. Works on a single adapter if you don't use Bluetooth for other devices; otherwise a second adapter is recommended so BlueZ keeps running for headphones, mice, and keyboards."
                },
                "Select",
                current == AppMode::DirectHci,
                AppMode::DirectHci,
                cx,
            );
            let mut card = theme::card().child(theme::section_label("CONNECTION MODE"));
            if has_spare_adapter {
                card = card.child(direct_option).child(bluez_option);
            } else {
                card = card.child(bluez_option).child(direct_option);
            }
            card
        } else {
            theme::card()
                .child(theme::section_label("CONNECTION MODE"))
                .child(option(
                    "mode-direct-hci",
                    "Instant Wake (Direct HCI)",
                    "Dedicated USB Bluetooth dongle (recommended when you have 2+ adapters) or built-in adapter on WinUSB. Joy-Cons wake in ~270 ms on any button press without SYNC and run automatically in the background.",
                    "Select",
                    current == AppMode::DirectHci,
                    AppMode::DirectHci,
                    cx,
                ))
                .child(option(
                    "mode-windows-bt",
                    "Standard Windows Bluetooth",
                    "Uses Windows' built-in Bluetooth stack with zero driver changes. Includes opt-in immediate unpair + automatic pairing on SYNC.",
                    "Select",
                    current == AppMode::WindowsBluetooth,
                    AppMode::WindowsBluetooth,
                    cx,
                ))
        }
    }

    fn appearance_card(&self, cx: &mut Context<Self>) -> Div {
        let current = self.settings.config.theme;
        let choice = |id: &'static str, target: ThemePreference, cx: &mut Context<Self>| {
            let selected = current == target;
            theme::button(
                id,
                target.label(),
                true,
                if selected {
                    theme::Tone::Primary
                } else {
                    theme::Tone::Secondary
                },
                cx.listener(move |this, _, _, cx| {
                    if this.settings.config.theme == target {
                        return;
                    }
                    this.settings.config.theme = target;
                    if let Err(err) = this.settings.config.save() {
                        this.state.error = Some(err);
                    }
                    cx.notify();
                }),
            )
        };

        theme::card()
            .child(theme::section_label("APPEARANCE"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(choice("theme-system", ThemePreference::System, cx))
                    .child(choice("theme-light", ThemePreference::Light, cx))
                    .child(choice("theme-dark", ThemePreference::Dark, cx)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::palette().subtle))
                    .child("System follows your desktop light or dark mode automatically."),
            )
    }

    fn background_startup_card(&self, cx: &mut Context<Self>) -> Div {
        let start_with_os = self.settings.config.start_with_windows;
        let minimize_to_tray = self.settings.config.minimize_to_tray;
        let sleep_on_stop = self.settings.config.direct_hci_sleep_on_stop;

        theme::card()
            .child(theme::section_label("BACKGROUND & STARTUP"))
            .child(theme::toggle(
                "toggle-start-with-windows",
                "Start JoyPair when I sign in",
                "Launches JoyPair minimized in the system tray at login so your Joy-Cons wake automatically without opening the app.",
                start_with_os,
                true,
                cx.listener(|this, _, _, cx| {
                    this.toggle_start_with_windows(cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-minimize-to-tray",
                "Keep running in system tray when closed",
                "In Instant Wake Mode, closing the window hides JoyPair to the tray so controllers stay connected. Use Quit in the tray menu to exit.",
                minimize_to_tray,
                true,
                cx.listener(|this, _, _, cx| {
                    this.toggle_minimize_to_tray(cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-sleep-on-quit",
                "Put Joy-Cons to sleep when quitting",
                "Sends low-power SLEEP (0x06 0x00) on exit so controllers wake cleanly on the next button press.",
                sleep_on_stop,
                true,
                cx.listener(|this, _, _, cx| {
                    this.toggle_direct_sleep_on_stop(cx);
                }),
            ))
    }

    fn gamepad_settings_card(&self, cx: &mut Context<Self>) -> Div {
        let is_direct = self.settings.config.mode == AppMode::DirectHci;
        let driver_available = if is_direct {
            self.direct_hci_snapshot.driver_available
        } else {
            self.input_snapshot.driver_available
        };
        let outputs = if is_direct {
            &self.direct_hci_snapshot.outputs
        } else {
            &self.input_snapshot.outputs
        };
        let dsu_status = if is_direct {
            self.direct_hci_snapshot.dsu_status.as_deref()
        } else {
            self.input_snapshot.dsu_status.as_deref()
        };
        let monitoring = self.settings.config.input_monitoring;
        let virtual_gamepad = self.settings.config.virtual_gamepad;
        let vpad_kind = self.settings.config.virtual_gamepad_kind;
        let dsu_server = self.settings.config.dsu_server;
        let merge = self.settings.config.merge_joycons;
        let swap = self.settings.config.swap_ab_xy;

        let kind_choice = |id: &'static str, target: VirtualGamepadKind, cx: &mut Context<Self>| {
            let selected = vpad_kind == target;
            theme::button(
                id,
                target.label(),
                virtual_gamepad,
                if selected {
                    theme::Tone::Primary
                } else {
                    theme::Tone::Secondary
                },
                cx.listener(move |this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.virtual_gamepad_kind = target;
                    this.apply_input_settings(next, cx);
                }),
            )
        };

        let mut card = theme::card().child(theme::section_label("VIRTUAL GAMEPAD & MOTION"));
        if !is_direct {
            card = card.child(theme::toggle(
                "toggle-input-monitoring",
                "Read controller input",
                if cfg!(target_os = "linux") {
                    "Reads Nintendo Switch /dev/hidraw reports passively (battery, sticks, buttons, and raw IMU) without interfering with hid-nintendo."
                } else {
                    "Decodes native Windows HID reports, battery, sticks, buttons and raw IMU data."
                },
                monitoring,
                self.input_snapshot.supported,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.monitoring = !next.monitoring;
                    if !next.monitoring {
                        next.virtual_gamepad = false;
                        next.dsu_server = false;
                    }
                    this.apply_input_settings(next, cx);
                }),
            ));
        }

        let mut kind_row = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2();
        if cfg!(target_os = "linux") {
            kind_row = kind_row.child(kind_choice(
                "vpad-kind-switch",
                VirtualGamepadKind::SwitchNative,
                cx,
            ));
        }
        kind_row = kind_row
            .child(kind_choice("vpad-kind-x360", VirtualGamepadKind::Xbox360, cx))
            .child(kind_choice("vpad-kind-ds4", VirtualGamepadKind::DualShock4, cx));

        card = card
            .child(theme::toggle(
                "toggle-virtual-gamepad",
                if cfg!(target_os = "linux") {
                    "Virtual controller (/dev/uhid & /dev/uinput)"
                } else {
                    "Virtual controller (ViGEmBus)"
                },
                if cfg!(target_os = "linux") {
                    "Exposes Direct HCI Joy-Cons as authentic Switch HID devices (real Steam Joy-Cons + raw HD Rumble), or as Xbox 360 / DualShock 4 (with gyro)."
                } else {
                    "Exposes connected Joy-Cons as an Xbox 360 or DualShock 4 (with gyro) controller. Turn off in Standard BT mode if Steam Input handles your Joy-Cons directly."
                },
                virtual_gamepad,
                true,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.virtual_gamepad = !next.virtual_gamepad;
                    if next.virtual_gamepad {
                        next.monitoring = true;
                    }
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .child(kind_row)
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(theme::palette().subtle))
                            .child(if cfg!(target_os = "linux") {
                                "Native Joy-Con (UHID) exposes real Nintendo Switch HID devices so Linux hid-nintendo, Steam Input, and SDL get native Joy-Con icons, gyro, L/R combining, and raw Nintendo HD Rumble. Xbox 360 (/dev/uinput) and DualShock 4 (/dev/uhid + gyro) are also available."
                            } else {
                                "Xbox 360 (default) works with every XInput game. DualShock 4 (Gyro) emulates a PS4 controller so Steam Input and emulators receive 6-axis gyro (games will show PlayStation prompts)."
                            }),
                    ),
            )
            .child(theme::toggle(
                "toggle-dsu-server",
                "Cemuhook DSU motion server (UDP 26760)",
                match dsu_status {
                    Some(status) if dsu_server => {
                        if cfg!(target_os = "linux") {
                            format!("Listening on {status}. Works standalone with Dolphin, Cemu, Ryujinx, and Yuzu.")
                        } else {
                            format!("Listening on {status}. Works with Dolphin, Cemu, Ryujinx, and Yuzu without needing ViGEmBus.")
                        }
                    }
                    _ => if cfg!(target_os = "linux") {
                        "Streams calibrated 6-axis gyro and accel on 127.0.0.1:26760 for Dolphin, Cemu, Ryujinx, and Yuzu (works standalone).".into()
                    } else {
                        "Streams calibrated 6-axis gyro and accel on 127.0.0.1:26760 for Dolphin, Cemu, Ryujinx, and Yuzu (no ViGEmBus required).".into()
                    },
                },
                dsu_server,
                true,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.dsu_server = !next.dsu_server;
                    if next.dsu_server {
                        next.monitoring = true;
                    }
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-merge-joycons",
                "Merge Joy-Cons into one gamepad",
                "Presents a left and right Joy-Con as one controller (using the right Joy-Con gyro). Turn off for two separate pads or independent L/R motion.",
                merge,
                virtual_gamepad || dsu_server,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.merge_joycons = !next.merge_joycons;
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child(theme::toggle(
                "toggle-swap-abxy",
                "Swap A/B and X/Y",
                "Off keeps physical positions (Nintendo B becomes Xbox A / DS4 Cross). On keeps the printed labels.",
                swap,
                virtual_gamepad || dsu_server,
                cx.listener(|this, _, _, cx| {
                    let mut next = this.input_settings();
                    next.swap_ab_xy = !next.swap_ab_xy;
                    this.apply_input_settings(next, cx);
                }),
            ))
            .child({
                let hidraw_permission_error = if cfg!(target_os = "linux") && !is_direct {
                    self.input_snapshot
                        .error
                        .as_deref()
                        .filter(|e| e.contains("hidraw"))
                        .map(|e| e.to_string())
                } else {
                    None
                };
                let access_ok = driver_available && hidraw_permission_error.is_none();
                let mut status_row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_auto()
                            .min_w(px(160.0))
                            .child(theme::dot(if access_ok {
                                theme::palette().green
                            } else {
                                theme::palette().yellow
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(theme::palette().muted))
                                    .child(if cfg!(target_os = "linux") {
                                        if let Some(err) = hidraw_permission_error.as_deref() {
                                            err.to_string()
                                        } else if driver_available {
                                            match vpad_kind {
                                                VirtualGamepadKind::Xbox360 => {
                                                    "/dev/uinput accessible.".to_string()
                                                }
                                                VirtualGamepadKind::SwitchNative
                                                | VirtualGamepadKind::DualShock4 => {
                                                    "/dev/uhid accessible.".to_string()
                                                }
                                            }
                                        } else if let Some(err) = self
                                            .direct_hci_snapshot
                                            .error
                                            .as_deref()
                                            .filter(|e| {
                                                e.starts_with("/dev/uhid")
                                                    || e.starts_with("/dev/uinput")
                                            })
                                        {
                                            err.to_string()
                                        } else {
                                            match vpad_kind {
                                                VirtualGamepadKind::Xbox360 => {
                                                    "/dev/uinput isn't accessible to your user yet. Wakes, preview, and DSU still work.".to_string()
                                                }
                                                VirtualGamepadKind::SwitchNative
                                                | VirtualGamepadKind::DualShock4 => {
                                                    "/dev/uhid isn't accessible to your user yet. Wakes, preview, and DSU still work.".to_string()
                                                }
                                            }
                                        }
                                    } else if driver_available {
                                        "ViGEmBus detected.".to_string()
                                    } else {
                                        "ViGEmBus is not installed. Controller wakes and live preview still work without it.".to_string()
                                    }),
                            ),
                    );
                if cfg!(target_os = "linux") && !access_ok {
                    let busy = self.direct_hci_snapshot.driver_busy;
                    status_row = status_row.child(theme::button(
                        "linux-enable-udev",
                        "Enable access (Polkit)...",
                        !busy,
                        theme::Tone::Secondary,
                        cx.listener(|this, _, _, cx| {
                            this.direct_hci.setup_linux_virtual_devices();
                            cx.notify();
                        }),
                    ));
                }
                status_row
            });

        if !outputs.is_empty() {
            card = card.child(div().flex().flex_wrap().gap_2().children(outputs.iter().map(
                |output| {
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
                },
            )));
        }
        card
    }

    fn direct_hci_adapters_card(&self, cx: &mut Context<Self>) -> Div {
        let snap = &self.direct_hci_snapshot;
        let selected_id = self.effective_direct_adapter_id();
        let single_adapter = snap.adapters.len() == 1;
        let busy = snap.driver_busy;
        let mut card = theme::card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(theme::section_label("BLUETOOTH ADAPTER & DRIVER"))
                .child(theme::button(
                    "settings-refresh-adapters",
                    "Refresh",
                    !busy,
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.direct_hci.refresh_adapters();
                        cx.notify();
                    }),
                )),
        );

        if snap.adapters.is_empty() {
            card = card.child(theme::muted(
                "No USB Bluetooth adapters were detected. Plug in a Bluetooth dongle and select Refresh.",
            ));
        } else {
            for (idx, adapter) in snap.adapters.iter().enumerate() {
                let is_selected = selected_id.as_deref() == Some(adapter.id.as_str());
                let adapter_id = adapter.id.clone();
                let status_badge = theme::badge(
                    if adapter.direct_ready {
                        "Instant Wake ready"
                    } else if cfg!(target_os = "linux") {
                        "Linux BlueZ"
                    } else {
                        "Windows Bluetooth"
                    },
                    if adapter.direct_ready {
                        theme::palette().green
                    } else {
                        theme::palette().yellow
                    },
                );

                let action_btn = if let Some(instance_id) = adapter.instance_id.clone() {
                    if cfg!(target_os = "linux") {
                        if adapter.direct_ready {
                            Some(theme::button(
                                format!("direct-restore-{idx}"),
                                "Restore BlueZ",
                                !busy,
                                theme::Tone::Secondary,
                                cx.listener(move |this, _, _, cx| {
                                    this.restore_direct_adapter(instance_id.clone(), cx);
                                }),
                            ))
                        } else {
                            let adapter_for_modal = adapter.clone();
                            Some(theme::button(
                                format!("direct-bind-{idx}"),
                                "Set up for Direct HCI...",
                                !busy,
                                theme::Tone::Secondary,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_direct_bind = Some(adapter_for_modal.clone());
                                    cx.notify();
                                }),
                            ))
                        }
                    } else {
                        let is_winusb =
                            adapter.direct_ready || adapter.driver_hint.starts_with("WinUSB");
                        if is_winusb {
                            Some(theme::button(
                                format!("direct-restore-{idx}"),
                                "Restore Windows BT",
                                !busy,
                                theme::Tone::Secondary,
                                cx.listener(move |this, _, _, cx| {
                                    this.restore_direct_adapter(instance_id.clone(), cx);
                                }),
                            ))
                        } else if !single_adapter {
                            let adapter_for_modal = adapter.clone();
                            Some(theme::button(
                                format!("direct-bind-{idx}"),
                                "Bind WinUSB...",
                                !busy,
                                theme::Tone::Secondary,
                                cx.listener(move |this, _, _, cx| {
                                    this.pending_direct_bind = Some(adapter_for_modal.clone());
                                    cx.notify();
                                }),
                            ))
                        } else {
                            None
                        }
                    }
                } else {
                    None
                };

                let mut bottom_row = div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_auto()
                            .min_w(px(120.0))
                            .text_xs()
                            .text_color(rgb(theme::palette().subtle))
                            .child(adapter.driver_hint.clone()),
                    );
                if let Some(btn) = action_btn {
                    bottom_row = bottom_row.child(btn);
                }

                let mut badges = div().flex().items_center().flex_wrap().gap_1();
                if adapter.is_external == Some(true) {
                    badges = badges.child(theme::badge(
                        if single_adapter {
                            "External dongle (only adapter)"
                        } else {
                            "External dongle"
                        },
                        if single_adapter {
                            theme::palette().yellow
                        } else {
                            theme::palette().accent
                        },
                    ));
                } else if adapter.is_external == Some(false) {
                    badges = badges.child(theme::badge(
                        if single_adapter {
                            "Built-in (only adapter)"
                        } else {
                            "Built-in"
                        },
                        theme::palette().subtle,
                    ));
                }
                badges = badges.child(status_badge);

                let mut row = div()
                    .id(("direct-adapter", idx))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(if is_selected {
                        theme::palette().accent
                    } else {
                        theme::palette().border
                    }))
                    .bg(if is_selected {
                        rgba((theme::palette().accent << 8) | 0x1a)
                    } else {
                        rgb(theme::palette().elevated)
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_auto()
                                    .min_w(px(120.0))
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(theme::palette().text))
                                    .child(format!(
                                        "{} ({:04X}:{:04X})",
                                        adapter.label, adapter.vid, adapter.pid
                                    )),
                            )
                            .child(badges),
                    )
                    .child(bottom_row);

                if !snap.running {
                    row = row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_direct_adapter_id = Some(adapter_id.clone());
                        cx.notify();
                    }));
                }
                card = card.child(row);
            }
        }

        if !cfg!(target_os = "linux")
            && single_adapter
            && let Some(only) = snap
                .adapters
                .first()
                .filter(|a| !a.direct_ready && !a.driver_hint.starts_with("WinUSB"))
                .cloned()
        {
            card = card.child(
                div()
                    .id("settings-advanced-toggle")
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(theme::palette().accent))
                    .child(if self.direct_advanced_open {
                        "Hide built-in adapter bind option"
                    } else {
                        "Advanced: bind built-in / only adapter to WinUSB"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.direct_advanced_open = !this.direct_advanced_open;
                        cx.notify();
                    })),
            );
            if self.direct_advanced_open {
                card = card
                    .child(theme::muted(
                        "Warning: Binding your only Bluetooth adapter temporarily disables Windows Bluetooth (headphones, mice, keyboards) until you click Restore Windows BT.",
                    ))
                    .child(
                        div().flex().items_center().gap_2().child(theme::button(
                            "settings-bind-single",
                            "Bind built-in adapter to WinUSB...",
                            !busy && only.instance_id.is_some(),
                            theme::Tone::Danger,
                            cx.listener(move |this, _, _, cx| {
                                this.pending_direct_bind = Some(only.clone());
                                cx.notify();
                            }),
                        )),
                    );
            }
        }
        card
    }

    fn direct_hci_advanced_drawer(&self, cx: &mut Context<Self>) -> Div {
        let snap = &self.direct_hci_snapshot;
        let open = self.direct_log_open;
        let mut card = theme::card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(theme::section_label("ADVANCED & DIAGNOSTICS"))
                .child(
                    div()
                        .id("direct-diag-toggle")
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(theme::palette().accent))
                        .child(if open { "Hide" } else { "Show" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.direct_log_open = !this.direct_log_open;
                            cx.notify();
                        })),
                ),
        );

        if !open {
            return card;
        }

        if snap.running {
            if let Some(addr) = snap.local_addr {
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(theme::badge(format!("Host {addr}"), theme::palette().accent)),
                );
            }
            if let Some(fw) = &snap.firmware_status {
                card = card.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::palette().muted))
                        .child(format!("Firmware: {fw}")),
                );
            }
            card = card.child(
                div().flex().items_center().gap_2().child(theme::button(
                    "diag-sleep-all",
                    "Sleep all Joy-Cons now",
                    snap.ready && !snap.controllers.is_empty(),
                    theme::Tone::Secondary,
                    cx.listener(|this, _, _, cx| {
                        this.direct_hci.sleep_all();
                        cx.notify();
                    }),
                )),
            );
        }

        if !snap.paired_controllers.is_empty() {
            card = card.child(theme::section_label("STORED LINK KEYS (ENCRYPTED)"));
            for entry in &snap.paired_controllers {
                let addr = entry.addr;
                let label = entry
                    .kind
                    .map_or("Joy-Con / Switch controller", ControllerKind::label);
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(theme::palette().elevated))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0()
                                .flex_auto()
                                .min_w(px(120.0))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgb(theme::palette().subtle))
                                        .child(addr.to_string()),
                                ),
                        )
                        .child(theme::button(
                            format!("direct-forget-{addr}"),
                            "Forget",
                            !entry.connected,
                            theme::Tone::Danger,
                            cx.listener(move |this, _, _, cx| {
                                this.direct_hci.forget_controller(addr);
                                cx.notify();
                            }),
                        )),
                );
            }
        }

        card = card.child(theme::section_label("ACTIVITY LOG"));
        if snap.logs.is_empty() {
            card = card.child(theme::muted("No Direct HCI events yet."));
        } else {
            let mut list = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_3()
                .rounded_md()
                .bg(rgb(theme::palette().rail));
            for line in snap.logs.iter().rev().take(12).rev() {
                list = list.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::palette().muted))
                        .child(line.clone()),
                );
            }
            card = card.child(list);
        }
        card
    }

    // -------------------------------------------------------------------------
    // State Transitions & Actions
    // -------------------------------------------------------------------------

    pub(super) fn effective_direct_adapter_id(&self) -> Option<String> {
        let adapters = &self.direct_hci_snapshot.adapters;
        if let Some(selected) = &self.selected_direct_adapter_id
            && adapters.iter().any(|a| &a.id == selected)
        {
            return Some(selected.clone());
        }
        if let Some(saved) = &self.settings.config.direct_hci_adapter
            && let Some(found) = adapters.iter().find(|a| {
                a.id.eq_ignore_ascii_case(saved)
                    || (a.vid != 0
                        && format!("{:04x}:{:04x}", a.vid, a.pid).eq_ignore_ascii_case(saved))
            })
        {
            return Some(found.id.clone());
        }
        adapters
            .iter()
            .find(|a| a.direct_ready && a.is_external == Some(true))
            .or_else(|| adapters.iter().find(|a| a.direct_ready))
            .or_else(|| adapters.iter().find(|a| a.is_external == Some(true)))
            .or_else(|| adapters.first())
            .map(|a| a.id.clone())
    }

    pub(super) fn set_app_mode(&mut self, mode: AppMode, cx: &mut Context<Self>) {
        if self.settings.config.mode == mode {
            return;
        }
        if self.preview_mode {
            self.settings.config.mode = mode;
            cx.notify();
            return;
        }
        let mut config = self.settings.config.clone();
        config.mode = mode;
        if let Err(error) = config.save() {
            self.state.error = Some(format!(
                "Mode changed for this run, but could not be saved: {error}"
            ));
        }
        self.settings.config = config;
        self.sync_services_for_mode();
        cx.notify();
    }

    pub(super) fn sync_services_for_mode(&mut self) {
        if self.preview_mode {
            return;
        }
        match self.settings.config.mode {
            AppMode::DirectHci => {
                // Hand virtual gamepad and DSU server ownership to DirectHciService while in Instant Wake Mode.
                let mut native_input = self.input_settings();
                native_input.virtual_gamepad = false;
                native_input.dsu_server = false;
                self.input.update_settings(native_input);

                self.direct_hci.update_input_settings(self.input_settings());
                let adapter_id = self
                    .settings
                    .config
                    .direct_hci_adapter
                    .clone()
                    .or_else(|| self.effective_direct_adapter_id());
                self.direct_hci.set_auto_run(
                    true,
                    adapter_id,
                    self.settings.config.direct_hci_sleep_on_stop,
                );
            }
            AppMode::WindowsBluetooth => {
                self.direct_hci.set_auto_run(
                    false,
                    None,
                    self.settings.config.direct_hci_sleep_on_stop,
                );
                self.input.update_settings(self.input_settings());
            }
        }
    }

    pub(super) fn toggle_start_with_windows(&mut self, cx: &mut Context<Self>) {
        let next = !self.settings.config.start_with_windows;
        if !self.preview_mode
            && let Err(error) = crate::startup::set_start_with_os(next)
        {
            self.state.error = Some(error);
            cx.notify();
            return;
        }
        let mut config = self.settings.config.clone();
        config.start_with_windows = next;
        if let Err(error) = config.save() {
            self.state.error = Some(format!(
                "Startup setting applied, but could not be saved: {error}"
            ));
        }
        self.settings.config = config;
        cx.notify();
    }

    pub(super) fn toggle_minimize_to_tray(&mut self, cx: &mut Context<Self>) {
        let mut config = self.settings.config.clone();
        config.minimize_to_tray = !config.minimize_to_tray;
        if let Err(error) = config.save() {
            self.state.error = Some(format!(
                "Setting changed for this run, but could not be saved: {error}"
            ));
        }
        self.settings.config = config;
        cx.notify();
    }

    pub(super) fn toggle_direct_sleep_on_stop(&mut self, cx: &mut Context<Self>) {
        let mut config = self.settings.config.clone();
        config.direct_hci_sleep_on_stop = !config.direct_hci_sleep_on_stop;
        if let Err(error) = config.save() {
            self.state.error = Some(format!(
                "Setting changed for this run, but could not be saved: {error}"
            ));
        }
        self.settings.config = config;
        cx.notify();
    }

    pub(super) fn bind_direct_adapter(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.state.notice = Some("Design preview: driver was not changed.".into());
            cx.notify();
            return;
        }
        // Persist the user's chosen adapter (prefer VID:PID so Linux survives hciX renumbering).
        let remembered = self
            .direct_hci_snapshot
            .adapters
            .iter()
            .find(|a| {
                a.instance_id.as_deref() == Some(instance_id.as_str())
                    || a.id.eq_ignore_ascii_case(&instance_id)
            })
            .map(|a| {
                if a.vid != 0 {
                    format!("{:04X}:{:04X}", a.vid, a.pid)
                } else {
                    a.id.clone()
                }
            })
            .unwrap_or_else(|| instance_id.clone());
        let mut config = self.settings.config.clone();
        config.direct_hci_adapter = Some(remembered.clone());
        let _ = config.save();
        self.settings.config = config;

        // Make sure we are in DirectHci auto-run mode so binding immediately starts listening!
        if self.settings.config.mode != AppMode::DirectHci {
            self.set_app_mode(AppMode::DirectHci, cx);
        } else {
            self.direct_hci.set_auto_run(
                true,
                Some(remembered),
                self.settings.config.direct_hci_sleep_on_stop,
            );
        }
        self.direct_hci.bind_winusb(instance_id);
        cx.notify();
    }

    pub(super) fn restore_direct_adapter(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.state.notice = Some("Design preview: driver was not changed.".into());
            cx.notify();
            return;
        }
        let mut config = self.settings.config.clone();
        config.direct_hci_adapter = None;
        let _ = config.save();
        self.settings.config = config;
        self.direct_hci.restore_windows_bluetooth(instance_id);
        let mut native_input = self.input_settings();
        if self.settings.config.mode == AppMode::DirectHci {
            native_input.virtual_gamepad = false;
            native_input.dsu_server = false;
        }
        self.input.update_settings(native_input);
        cx.notify();
    }

    pub(super) fn direct_bind_modal(&self, adapter: &AdapterInfo, cx: &mut Context<Self>) -> Div {
        let single_adapter = self.direct_hci_snapshot.adapters.len() <= 1;
        let instance_id = adapter.instance_id.clone().unwrap_or_default();
        let warning = if cfg!(target_os = "linux") {
            if single_adapter {
                "This is your only Bluetooth adapter. Powering it off for Direct HCI temporarily pauses BlueZ (headphones, mice, keyboards) until you click Restore BlueZ."
            } else {
                "BlueZ will stop using this adapter while Direct HCI owns it. Your other Bluetooth adapter stays untouched."
            }
        } else if single_adapter {
            "This is your only Bluetooth adapter. Binding WinUSB temporarily disables Windows Bluetooth (headphones, mice, keyboards) until you click Restore Windows BT."
        } else {
            "Windows Bluetooth will stop using this adapter while it is bound to WinUSB. Your other Bluetooth adapter stays untouched."
        };

        theme::modal(480.0)
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .child("Set up adapter for Instant Wake?"),
            )
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!(
                        "{} ({:04X}:{:04X})",
                        adapter.label, adapter.vid, adapter.pid
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(theme::palette().yellow))
                    .child(warning),
            )
            .child(theme::muted(
                "Note: Joy-Con pairings are bound to one Bluetooth adapter at a time. If your controllers were paired to another adapter, Windows Bluetooth, or a Switch, pair them again with SYNC after switching.",
            ))
            .child(theme::muted(if cfg!(target_os = "linux") {
                "JoyPair will ask for your password once (Polkit) to power off this adapter via `btmgmt`, grant itself CAP_NET_ADMIN (`setcap`), enable `/dev/uhid` & `/dev/uinput` (`70-joypair.rules`), and automatically restart. You can restore BlueZ anytime in one click."
            } else {
                "JoyPair uses Microsoft's inbox WinUSB.sys and leaves your OEM Bluetooth driver untouched in Windows DriverStore. You can restore Windows Bluetooth anytime in one click in Settings (or with `joypair-cli direct restore`)."
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::palette().subtle))
                    .child(if cfg!(target_os = "linux") {
                        format!("HCI Interface: {instance_id}")
                    } else {
                        format!("PnP Instance: {instance_id}")
                    }),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(theme::button(
                        "cancel-direct-bind",
                        "Cancel",
                        true,
                        theme::Tone::Secondary,
                        cx.listener(|this, _, _, cx| {
                            this.pending_direct_bind = None;
                            cx.notify();
                        }),
                    ))
                    .child(theme::button(
                        "confirm-direct-bind",
                        if cfg!(target_os = "linux") {
                            "Set up & restart"
                        } else {
                            "Bind WinUSB"
                        },
                        !instance_id.is_empty(),
                        if single_adapter {
                            theme::Tone::Danger
                        } else {
                            theme::Tone::Primary
                        },
                        cx.listener(move |this, _, _, cx| {
                            this.pending_direct_bind = None;
                            this.bind_direct_adapter(instance_id.clone(), cx);
                        }),
                    )),
            )
    }
}

pub(super) fn direct_hci_heading(snap: &DirectHciSnapshot) -> (String, u32) {
    if !snap.supported {
        return ("Windows or Linux required".into(), theme::palette().yellow);
    }
    if snap.driver_busy {
        return ("Switching USB driver...".into(), theme::palette().yellow);
    }
    if snap.running {
        if !snap.ready {
            return ("Starting Bluetooth adapter...".into(), theme::palette().yellow);
        }
        if snap.pairing_mode {
            let secs = snap
                .pairing_seconds_left
                .map(|s| format!(" ({s}s)"))
                .unwrap_or_default();
            return (
                format!("Pairing — hold SYNC on your Joy-Con{secs}"),
                theme::palette().accent,
            );
        }
        let live = snap.controllers.len();
        if live > 0 {
            return (
                format!(
                    "{live} Joy-Con{} connected",
                    if live == 1 { "" } else { "s" }
                ),
                theme::palette().green,
            );
        }
        return (
            "Ready — press any button on a paired Joy-Con".into(),
            theme::palette().green,
        );
    }
    if !snap.probed {
        return ("Starting Bluetooth adapter...".into(), theme::palette().yellow);
    }
    if let Some(ready) = snap.adapters.iter().find(|a| a.direct_ready) {
        return (format!("Connecting to {}...", ready.label), theme::palette().yellow);
    }
    if !snap.adapters.is_empty() {
        return (
            "One-time adapter setup needed".into(),
            theme::palette().yellow,
        );
    }
    ("Plug in a USB Bluetooth dongle".into(), theme::palette().subtle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputSettings;

    #[test]
    fn heading_reflects_running_and_adapter_states() {
        let mut snap = DirectHciSnapshot::initial(InputSettings::default());
        snap.supported = true;
        let (title, _) = direct_hci_heading(&snap);
        assert!(title.contains("Starting Bluetooth adapter"));

        snap.probed = true;
        let (title, _) = direct_hci_heading(&snap);
        assert!(title.contains("Bluetooth dongle"));

        snap.adapters.push(AdapterInfo {
            id: "usb#0bda".into(),
            instance_id: Some("USB\\VID_0BDA&PID_B850\\00e04c000001".into()),
            label: "Realtek Bluetooth Adapter".into(),
            vid: 0x0BDA,
            pid: 0xB850,
            direct_ready: true,
            is_external: Some(false),
            driver_hint: "WinUSB (ready)".into(),
        });
        let (title, _) = direct_hci_heading(&snap);
        assert!(title.contains("Connecting to Realtek"));

        snap.running = true;
        snap.ready = true;
        snap.pairing_mode = true;
        snap.pairing_seconds_left = Some(42);
        let (title, _) = direct_hci_heading(&snap);
        assert!(title.contains("Pairing"));
        assert!(title.contains("42s"));
    }
}
