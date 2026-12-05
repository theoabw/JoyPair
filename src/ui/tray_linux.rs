//! Native Linux / KDE Plasma system tray using `org.kde.StatusNotifierItem`
//! and `com.canonical.dbusmenu` over session D-Bus (`zbus`), with zero GTK
//! dependencies.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

pub(super) enum Action {
    Show,
    Quit,
}

type Pixmap = (i32, i32, Vec<u8>);
type ToolTip = (String, Vec<Pixmap>, String, String);
type MenuProps = HashMap<String, OwnedValue>;
type MenuLayoutNode = (i32, MenuProps, Vec<OwnedValue>);

struct SharedTrayState {
    status_text: Mutex<String>,
    revision: AtomicU32,
    actions: Sender<Action>,
}

struct StatusNotifierItemIface {
    state: Arc<SharedTrayState>,
    pixmap: Vec<Pixmap>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItemIface {
    #[zbus(property)]
    fn category(&self) -> &'static str {
        "Hardware"
    }

    #[zbus(property)]
    fn id(&self) -> &'static str {
        "joypair"
    }

    #[zbus(property)]
    fn title(&self) -> &'static str {
        "JoyPair"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked("/MenuBar")
    }

    #[zbus(property)]
    fn icon_name(&self) -> &'static str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.pixmap.clone()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> ToolTip {
        let desc = self
            .state
            .status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "JoyPair".into());
        (String::new(), Vec::new(), "JoyPair".into(), desc)
    }

    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.state.actions.send(Action::Show);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        let _ = self.state.actions.send(Action::Show);
    }

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct DbusMenuIface {
    state: Arc<SharedTrayState>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl DbusMenuIface {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &'static str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &'static str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        _recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, MenuLayoutNode) {
        let rev = self.state.revision.load(Ordering::Relaxed);
        if parent_id != 0 {
            return (rev, (parent_id, HashMap::new(), Vec::new()));
        }
        let status_text = self
            .state
            .status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "JoyPair".into());

        let item_status = make_menu_item(1, &status_text, false, false);
        let item_sep = make_menu_item(2, "", false, true);
        let item_show = make_menu_item(3, "Show JoyPair", true, false);
        let item_quit = make_menu_item(4, "Quit", true, false);

        let mut root_props = HashMap::new();
        root_props.insert(
            "children-display".to_string(),
            OwnedValue::from(zbus::zvariant::Str::from_static("submenu")),
        );
        (
            rev,
            (
                0,
                root_props,
                vec![item_status, item_sep, item_show, item_quit],
            ),
        )
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, MenuProps)> {
        let status_text = self
            .state
            .status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "JoyPair".into());
        ids.into_iter()
            .map(|id| (id, menu_props_for_id(id, &status_text)))
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> OwnedValue {
        let status_text = self
            .state
            .status_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| "JoyPair".into());
        menu_props_for_id(id, &status_text)
            .remove(name)
            .unwrap_or_else(|| OwnedValue::from(zbus::zvariant::Str::from_static("")))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked" {
            match id {
                3 => {
                    let _ = self.state.actions.send(Action::Show);
                }
                4 => {
                    let _ = self.state.actions.send(Action::Quit);
                }
                _ => {}
            }
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event_id, _, _) in events {
            if event_id == "clicked" {
                match id {
                    3 => {
                        let _ = self.state.actions.send(Action::Show);
                    }
                    4 => {
                        let _ = self.state.actions.send(Action::Quit);
                    }
                    _ => {}
                }
            }
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

fn menu_props_for_id(id: i32, status_text: &str) -> MenuProps {
    let mut props = HashMap::new();
    match id {
        1 => {
            if let Ok(val) = OwnedValue::try_from(Value::from(status_text)) {
                props.insert("label".into(), val);
            }
            props.insert("enabled".into(), OwnedValue::from(false));
            props.insert("visible".into(), OwnedValue::from(true));
        }
        2 => {
            props.insert(
                "type".into(),
                OwnedValue::from(zbus::zvariant::Str::from_static("separator")),
            );
            props.insert("visible".into(), OwnedValue::from(true));
        }
        3 => {
            props.insert(
                "label".into(),
                OwnedValue::from(zbus::zvariant::Str::from_static("Show JoyPair")),
            );
            props.insert("enabled".into(), OwnedValue::from(true));
            props.insert("visible".into(), OwnedValue::from(true));
        }
        4 => {
            props.insert(
                "label".into(),
                OwnedValue::from(zbus::zvariant::Str::from_static("Quit")),
            );
            props.insert("enabled".into(), OwnedValue::from(true));
            props.insert("visible".into(), OwnedValue::from(true));
        }
        _ => {}
    }
    props
}

fn make_menu_item(id: i32, label: &str, enabled: bool, separator: bool) -> OwnedValue {
    let mut props: MenuProps = HashMap::new();
    if separator {
        props.insert(
            "type".into(),
            OwnedValue::from(zbus::zvariant::Str::from_static("separator")),
        );
    } else {
        if let Ok(val) = OwnedValue::try_from(Value::from(label)) {
            props.insert("label".into(), val);
        }
        props.insert("enabled".into(), OwnedValue::from(enabled));
    }
    props.insert("visible".into(), OwnedValue::from(true));
    let node: MenuLayoutNode = (id, props, Vec::new());
    OwnedValue::try_from(Value::from(node))
        .unwrap_or_else(|_| OwnedValue::from(false))
}

pub(super) struct Tray {
    conn: Connection,
    state: Arc<SharedTrayState>,
    actions: Receiver<Action>,
    last_status: RefCell<String>,
}

impl Tray {
    pub(super) fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let (tx, rx) = mpsc::channel();
        let state = Arc::new(SharedTrayState {
            status_text: Mutex::new("JoyPair: starting".into()),
            revision: AtomicU32::new(1),
            actions: tx,
        });
        let pixmap = vec![(32, 32, rgba_to_argb_be(include_bytes!("../../resources/joypair-tray.rgba")))];
        let sni = StatusNotifierItemIface {
            state: Arc::clone(&state),
            pixmap,
        };
        let menu = DbusMenuIface {
            state: Arc::clone(&state),
        };

        let service_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let conn = Builder::session()?
            .name(service_name.as_str())?
            .serve_at("/StatusNotifierItem", sni)?
            .serve_at("/MenuBar", menu)?
            .build()?;

        let watcher = Proxy::new(
            &conn,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )?;
        watcher.call::<_, _, ()>("RegisterStatusNotifierItem", &(service_name.as_str(),))?;

        Ok(Self {
            conn,
            state,
            actions: rx,
            last_status: RefCell::new(String::new()),
        })
    }

    pub(super) fn poll(&self) -> Vec<Action> {
        self.actions.try_iter().collect()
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
            "{radio}: {paired} paired, {links} connected, {hid} HID, {unknown_links} unknown{}",
            if busy { ", working" } else { "" }
        );
        self.set_direct_status(&text);
    }

    pub(super) fn set_direct_status(&self, text: &str) {
        if *self.last_status.borrow() == text {
            return;
        }
        *self.last_status.borrow_mut() = text.to_string();
        if let Ok(mut guard) = self.state.status_text.lock() {
            *guard = text.to_string();
        }
        let rev = self.state.revision.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(iface_ref) = self
            .conn
            .object_server()
            .interface::<_, StatusNotifierItemIface>("/StatusNotifierItem")
        {
            let _ = zbus::block_on(StatusNotifierItemIface::new_tool_tip(
                iface_ref.signal_emitter(),
            ));
        }
        if let Ok(iface_ref) = self
            .conn
            .object_server()
            .interface::<_, DbusMenuIface>("/MenuBar")
        {
            let _ = zbus::block_on(DbusMenuIface::layout_updated(
                iface_ref.signal_emitter(),
                rev,
                0,
            ));
        }
    }
}

/// Convert raw `[R, G, B, A]` pixels to StatusNotifierItem network-byte-order `[A, R, G, B]`.
fn rgba_to_argb_be(rgba: &[u8]) -> Vec<u8> {
    let mut argb = Vec::with_capacity(rgba.len());
    for chunk in rgba.as_chunks::<4>().0 {
        argb.push(chunk[3]);
        argb.push(chunk[0]);
        argb.push(chunk[1]);
        argb.push(chunk[2]);
    }
    argb
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_rgba_tray_icon_to_argb_network_order() {
        let src = [0x11, 0x22, 0x33, 0xFF, 0xAA, 0xBB, 0xCC, 0x00];
        assert_eq!(
            rgba_to_argb_be(&src),
            vec![0xFF, 0x11, 0x22, 0x33, 0x00, 0xAA, 0xBB, 0xCC]
        );
        let embedded = include_bytes!("../../resources/joypair-tray.rgba");
        assert_eq!(rgba_to_argb_be(embedded).len(), 32 * 32 * 4);
    }
}
