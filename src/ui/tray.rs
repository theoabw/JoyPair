//! Windows tray resources live and are polled on the GPUI main thread.

use std::cell::RefCell;

use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};

pub(super) enum Action {
    Show,
    Quit,
}

pub(super) struct Tray {
    // Keep the native icon and its menu alive for the whole GUI lifecycle.
    icon: TrayIcon,
    status: MenuItem,
    show_id: MenuId,
    quit_id: MenuId,
    last_status: RefCell<String>,
}

impl Tray {
    pub(super) fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let menu = Menu::new();
        let status = MenuItem::new("JoyPair: starting", false, None);
        let show = MenuItem::new("Show JoyPair", true, None);
        let quit = MenuItem::new("Quit", true, None);
        menu.append_items(&[&status, &PredefinedMenuItem::separator(), &show, &quit])?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("JoyPair")
            .with_icon(Icon::from_rgba(icon_pixels(), 32, 32)?)
            .build()?;
        Ok(Self {
            icon,
            status,
            show_id: show.id().clone(),
            quit_id: quit.id().clone(),
            last_status: RefCell::new(String::new()),
        })
    }

    /// Drain tray events on the GUI thread. The caller performs the action so
    /// this module never needs access to a GPUI context.
    pub(super) fn poll(&self) -> Vec<Action> {
        let mut actions = Vec::new();
        for event in MenuEvent::receiver().try_iter() {
            if event.id == self.show_id {
                actions.push(Action::Show);
            } else if event.id == self.quit_id {
                actions.push(Action::Quit);
            }
        }
        for event in TrayIconEvent::receiver().try_iter() {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                actions.push(Action::Show);
            }
        }
        actions
    }

    pub(super) fn set_status(
        &self,
        paired: usize,
        links: usize,
        hid: usize,
        unknown_links: usize,
        adapter: Option<&crate::bluetooth::AdapterState>,
        busy: bool,
    ) {
        let radio = adapter.map_or("Checking Bluetooth radio...", super::radio_heading);
        let text = format!(
            "{radio}: {paired} paired, {links} Windows links, {hid} HID, {unknown_links} unknown links{}",
            if busy { ", working" } else { "" }
        );
        if *self.last_status.borrow() != text {
            self.status.set_text(&text);
            let _ = self.icon.set_tooltip(Some(&text));
            *self.last_status.borrow_mut() = text;
        }
    }

    pub(super) fn set_direct_status(&self, text: &str) {
        if *self.last_status.borrow() != text {
            self.status.set_text(text);
            let _ = self.icon.set_tooltip(Some(text));
            *self.last_status.borrow_mut() = text.to_string();
        }
    }
}

// Same 32x32 mark as the executable icon, embedded as raw RGBA for the tray.
fn icon_pixels() -> Vec<u8> {
    include_bytes!("../../resources/joypair-tray.rgba").to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_has_valid_rgba_dimensions() {
        let pixels = icon_pixels();
        assert_eq!(pixels.len(), 32 * 32 * 4);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] == 255)
        );
    }
}
